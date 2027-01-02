# Upgrading RWFW

Each section lists what an app has to change when it moves its RWFW tag. Breaking changes ship with a
compatibility shim for one alpha when that is cheap; the section says when the shim goes away.

## 0.1.0-alpha.41 → 0.1.0-alpha.42

Nothing to change. An app that looks for the text of an error of Postgres in its own code has the same problem on a server
that does not write in English: go by the code (`sqlx::error::DatabaseError::code`).

## 0.1.0-alpha.40 → 0.1.0-alpha.41

- **An app with `auth.guests` that runs without `rwfw dev`, `RWFW_ENV` or `env` in the config** declares its environment or sets
  `RWFW_SECRET_KEY`: without both it does not start. If a server ran like that, set the key, revoke the grants that are
  open and give them again: whoever read its log could make the links of the app's own mails.

### Steps of a job (R29)

Nothing changes for a job without steps ([docs/JOBS.md](docs/JOBS.md#steps)).

1. **Run `migrate` before serving** (`202612310001`). Until then the worker does not start.
2. **Enqueue the first job with steps** once every worker runs the new version: an older one would run its steps again.
3. **A job that already exists and gains steps** takes a new name, and the old type stays until its last one ends.
4. **An app with its own copy of `rwfw/queues/show`** adds the list `steps` to see them there.
5. **`rwfw agents sync`** updates the skill `rwfw-jobs`.

## 0.1.0-alpha.39 → 0.1.0-alpha.40

- **The hours in the bell** follow `schedule.timezone` when the app has one, and `notifications.timezone` before it. They
  were in UTC: an app that took the difference off by itself, in its copy of the template, stops doing it.
- **A page with `Cache-Control: public` or `s-maxage`** no longer sets the cookie `rwfw_csrf`. A form on such a page only
  worked for whoever already had the cookie; put it on a page of its own, or in a lazy frame.
- **A form field with the word `secret` in its name** (`client_secret`) comes back empty after a validation error, as one
  with `password` already did.

### The sign-in of each organization (R36)

Off by default ([docs/SSO.md](docs/SSO.md#the-sign-in-of-each-organization)).

1. **Run `migrate`** (mod-auth `202612290001`).
2. **An app with its own copy of `auth/login`** that turns `auth.org_sso` on adds the link: `{% if orgSso %}`, to
   `/auth/sso`.
3. **A path `/auth/sso` of the app's own** has to change its name.
4. **An app whose `Content-Security-Policy` has `form-action`** lets the addresses of the providers in: `/auth/sso` is a
   form, and the browser applies that rule to the redirect that follows.
5. **An app that deletes organizations** calls `org_sso::disconnect` first, in the same transaction.
6. **`rwfw agents sync`** updates the skill `rwfw-auth`.

Going back to alpha.39 with connections in the database: their people do not come in by the company until the app
goes forward again, and the sessions already open last until they expire.

## 0.1.0-alpha.38 → 0.1.0-alpha.39

- **Code that changes an email with `UserRepository::update`** now leaves the account unconfirmed: call
  `mod_auth::links::send_email_confirmation` after it. With `auth.email_confirmation: required`, the person sees
  `/auth/email/pending` until then.

### Counting queries and tracing (R32)

Nothing leaves the app until `trace.endpoint` says where ([docs/TRACING.md](docs/TRACING.md)).

1. **Run `migrate` before serving** (`202612280001`). Until then the worker does not start and enqueueing fails.
2. **A program that reads the log** finds `request{trace=… method=… route=…}` in the lines of a request, and
   `trace` in `job{…}`.
3. **An app that calls `set_metric_callback`** on RWFW's connection takes the place of the count, which then says 0.
4. **With `trace.endpoint`, the shutdown takes up to 5 s more**: `stop_grace_period` goes from 12 s to 17 s.
5. **A config section named `trace` of the app's own** has to change its name: the boot refuses the keys it does
   not know.

### Features by command (R31)

1. **Run `migrate`** (`202612280002`). An app that declares no feature neither reads the table nor listens to the
   bus ([docs/FEATURES.md](docs/FEATURES.md)).
2. **A template with a variable or a macro named `feature`** keeps its own, and does not reach RWFW's until it
   changes the name.

## 0.1.0-alpha.37 → 0.1.0-alpha.38

### Blocking an account (R40)

Nobody is blocked until someone blocks them ([docs/AUTH.md](docs/AUTH.md#blocking-an-account)).

1. **Run `migrate` before serving** (mod-auth `202612270001`). The boot stops without the new columns.
2. **An app, or a test, that makes `auth_users` itself** adds the columns. On Postgres:

   ```sql
   ALTER TABLE auth_users ADD COLUMN blocked_at TIMESTAMPTZ;
   ALTER TABLE auth_users ADD COLUMN blocked_by TEXT;
   ALTER TABLE auth_users ADD COLUMN blocked_reason TEXT;
   ```

   On SQLite, the same with `TEXT`.
3. **`rwfw_core::auth::find_user_by_id` gives `None` for a blocked account.** Code that uses it to show a name
   reads `auth_users` instead.
4. **SQL of the app that reads `auth_sessions`** goes: `rwfw_core::auth::find_current_user` and then `admit`. The
   block does not reach that SQL.
5. **A door of the app's own that uses `LoginUserUseCase` or `LocalAuthStrategy`** gets a 403 `account_blocked` for
   a blocked account. A token the app issues checks `find_user_by_id` too, besides `credentials_changed_at`.
6. **An app that has a block of its own** may go on with it. To give way to this one, call
   `mod_auth::accounts::block` for whoever is blocked today.
7. **`rwfw agents sync`** updates the skill `rwfw-auth`.

Block the first account after alpha.38 is in every instance: one of alpha.37 on the same database lets the person
in. For the same reason, **going back to alpha.37** lets back whoever is blocked.

### The panel of the queues (R30)

`/admin/queues` is off by default ([docs/JOBS.md](docs/JOBS.md#the-panel)). `migrate` creates the permissions
`jobs.view` and `jobs.retry`; the role `admin` may do both without them.

To turn it on, run `migrate` and set `jobs.panel: true`. The panel shows the jobs of every tenant, with their
errors and data: before giving `jobs.view` to a role, look at who has it. An app with a route `/admin/queues` of
its own, or with a permission of the same name for something else, leaves the panel off.

## 0.1.0-alpha.36 → 0.1.0-alpha.37

### Two-step sign-in (R39)

`auth.second_factor.enabled` is off by default ([docs/SECOND_FACTOR.md](docs/SECOND_FACTOR.md)). An app that
leaves it off changes only what follows.

1. **Run `migrate` before serving** (mod-auth `202612260001` and `202612260002`). The boot stops without the new
   columns.
2. **An app, or a test, that makes `auth_users` or `auth_sessions` itself** adds the columns. On Postgres:

   ```sql
   ALTER TABLE auth_users ADD COLUMN second_factor_at TIMESTAMPTZ;
   ALTER TABLE auth_sessions ADD COLUMN second_factor_at TIMESTAMPTZ;
   ALTER TABLE auth_sessions ADD COLUMN confirmed_at TIMESTAMPTZ;
   ```

   On SQLite, the same with `TEXT`. `auth_sessions` also has to have `created_at`, as mod-auth's always had.
3. **SQL of the app that reads `auth_sessions`** goes: `rwfw_core::auth::find_current_user` and then `admit`.
   The rule of the second step does not reach that SQL. It matters once someone turns it on.
4. **A page of the app that confirms the password by calling `enter` again** can give way to
   `rwfw_core::auth::Confirmed`, which works with two-step sign-in off too.
5. **`rwfw agents sync`** updates the skill `rwfw-auth`.

To turn it on:

1. Put alpha.37 in every instance first, with it off. An instance of alpha.36 on the same database lets people
   in with the first step alone.
2. Set `auth.second_factor.enabled: true`, and `required_roles` for who has to have it. Outside development
   and test, `RWFW_SECRET_KEY` needs 32 characters or more. In development, use `rwfw dev` or
   `RWFW_ENV=development`.
3. A way in of the app that uses `create_session` goes to `mod_auth::entry::enter`, or to
   `rwfw_core::auth::create_session_with` with `confirmed: true`: `required_roles` and `Confirmed` want a
   confirmed session.
4. Link `/auth/second-factor` from the account page.
5. Say who in the support may run `rwfw auth reset-second-factor`, and how they check who is asking.
6. An app with login pages of its own looks at the new ones: they use the same layout, and each may be changed
   by the file name.
7. A desktop app (`rwfw new app --tauri`) of the same project leaves it off, in the config of its shell:
   `.with_override("auth.second_factor.enabled", false)?`.

**Going back to alpha.36** after someone turned it on leaves those accounts with the first step alone. Take the
sessions that owe the code out first, or they become complete:

```sql
DELETE FROM auth_sessions
 WHERE second_factor_at IS NULL
   AND user_id IN (SELECT id FROM auth_users WHERE second_factor_at IS NOT NULL);
```

## 0.1.0-alpha.35 → 0.1.0-alpha.36

### API tokens (R35)

`api_tokens.enabled` is off by default, and an app that leaves it off changes only what follows
([docs/API_TOKENS.md](docs/API_TOKENS.md)).

1. **Run `migrate`** (core `202612260001`, the table `rwfw_api_tokens`).
2. **`rwfw_core::authz::Principal` and `Actor` have the variant `Token`.** Both are `#[non_exhaustive]`, so a
   `match` of the app with a `_` arm still compiles. A token falls in that arm: check that the arm refuses, and
   does not treat whoever falls in it as a user.
3. **Look for every comparison with `who.user_id()`** in a `Policy::refine` and use `who.is(column)`. For a
   token of the resource `user_id()` is `None`, and `who.user_id() == row.author` is true for a row without an
   author. `actor.user_id()` is `None` for a token: keep `actor.token_id()` in the app's records.
4. **`require_auth` of mod-auth on a route with `.guests()`** (`auth.guests` on) now sends whoever has no
   account to `/auth/guest`, as the framework's own redirect already did, and no longer to `/auth/login`.
5. **Copy `precognition.js`** again from the new version, to the app's assets: typing in a field now removes an
   error that came from the server.
6. **`rwfw agents sync`** updates the skill `rwfw-auth` and the block of the instruction files.

To turn API tokens on:

1. Add the section, with a `prefix` of the app's own:

   ```yaml
   api_tokens:
     enabled: true
     prefix: cs
   ```

2. Free the actions a token may do, one by one, with `Policy::token_passes` (and `VIEW` with them), or declare
   each type with `RwfwApp::api_tokens`. Leave out invitations, roles, passwords, emails and the tokens
   themselves.
3. Mark with `.tokens()` the routes a program calls. Each answer checks a resource or says `token.skip(..)`.
4. Add the page that creates, lists, rotates and revokes, on a route behind `rwfw_core::view::sensitive`
   where it shows a value.
5. Where the app takes a person out of a resource or deletes one, call `api_tokens::revoke_for` or
   `api_tokens::forget` in that transaction. Where it ends an account by itself, call
   `api_tokens::notify_review`.
6. Listen to `ApiTokensNeedReview` to tell whoever manages the resource. It needs a worker.

### An app with a table of keys of its own

Copy the keys into `rwfw_api_tokens` with the same id and the same hash, and nobody changes the value they
have. **The order matters:** `migrate`, then the copy, and only then `enabled` together with `.tokens()` on the
routes. Turned on before the copy, the programs stop.

The copy works when:

- a value has the exact form of the app's tokens: `{prefix}_` and 52 of `[a-z0-9]`, with `prefix` of 2 to 12.
  Another form is not read by the framework and stays with the app's own check;
- the table keeps the SHA-256 of the whole value, in lower-case hex.

With a table like `agent_tokens` (`id`, `organization_id`, `project_id`, `role`, `name`, `token_sha256`,
`hint`, `created_by`, `personal`, `created_at`, `rotated_at`, `expires_at`, `last_used_at`, `revoked_at`,
`revoked_by`), on Postgres:

```sql
INSERT INTO rwfw_api_tokens (
    id, tenant_id, resource_kind, resource_id, role, name, user_id, created_by,
    created_at, expires_at, last_used_at, revoked_at, revoked_by,
    token_hash, hint, secret_at, secret_by, secret_mark)
SELECT a.id,
       a.organization_id::text,                 -- what Resource::tenant returns; '' without a tenant
       'project',                               -- Resource::KIND, or the Kind's name
       replace(a.project_id::text, '-', ''),    -- the canonical text of the id
       a.role,                                  -- the role's name, as the code declares it
       a.name,
       CASE WHEN a.personal THEN a.created_by END,
       a.created_by,
       a.created_at,
       a.expires_at,
       a.last_used_at,
       a.revoked_at,
       a.revoked_by,
       CASE WHEN a.revoked_at IS NULL THEN a.token_sha256 END,
       a.hint,                                  -- the start of the value, such as cs_k3f7
       COALESCE(a.rotated_at, a.created_at),    -- when the value of now was made
       a.created_by,                            -- who saw the value
       u.credentials_changed_at                 -- their mark
  FROM agent_tokens a
  LEFT JOIN auth_users u ON u.id = a.created_by;
```

- `secret_by` is who saw the value, and `secret_mark` takes their `credentials_changed_at`. Copied now, a key
  made before a password reset serves again: where the app refused those, leave them out or set `revoked_at`.
- The statement takes `created_by` as who saw the value. Where someone else may rotate a key, use whoever
  rotated it last, both in `secret_by` and in the `JOIN` with `auth_users`. With the creator there, a reset of
  that person's password does not put the key in review.
- A key without an end needs one: `expires_at` is required. A rotation starts again with the length from
  `secret_at` to `expires_at`.
- Two keys that were not revoked, of the same owner on one resource, cannot have the same name (whatever the
  case), even if one expired: rename it, or set its `revoked_at`, first.
- A key whose role or type the code does not declare does not serve, and the list says `undeclared`.
- The app's table may keep what only the app knows, joined by the id. Read the end, the revocation, the
  rotation and the last use from `rwfw_api_tokens` alone.

## 0.1.0-alpha.34 → 0.1.0-alpha.35

### Guests (R34, part 2)

`auth.guests` is off by default, and nothing changes for an app that leaves it off
([docs/AUTH.md](docs/AUTH.md#guests)).

1. **Run `migrate`** (core `202612250001`, three tables: `rwfw_grants`, `rwfw_grant_links` and
   `rwfw_guest_sessions`).
2. **`rwfw_core::authz::Principal` has the variant `Guest`.** The enum is `#[non_exhaustive]`, so a `match`
   of the app already has a `_` arm and still compiles. A guest falls in that arm: check that the arm
   refuses, and does not treat whoever falls in it as a user. A guest only appears on a route with
   `.guests()`.
3. **`TestApp` has `guest` and `guest_as`**, and `rwfw_core::authz::testing` has
   `assert_filter_matches_guest`.
4. **`config::Links` built field by field takes `guest`.** `LinkKind` has the variant `Guest`.
5. **`rwfw agents sync`** updates the skill `rwfw-auth`.
6. **An app with SSO and `require_verified_email: false`:** whoever resets the password loses the link to a
   provider that did not confirm the email, and links it again by signing in with the password and then
   using the provider.

For an app that turns `auth.guests` on:

- It needs a mail transport, `app.url`, a worker on the `mail` queue, and `RWFW_SECRET_KEY` in every
  environment but development and test.
- A desktop shell of `rwfw new app --tauri` sends no mail: add `.with_override("auth.guests", false)?` to
  its `main.rs`.
- Keep the paths under `/auth/guest/` out of the proxy's logs: they carry the token.
- A grant does not follow the roles of the account: revoke in the transaction that takes the person out.

## 0.1.0-alpha.33 → 0.1.0-alpha.34

### Link by email, part 1 (R34)

`auth.login_link` is off by default ([docs/AUTH.md](docs/AUTH.md)).

1. **Run `migrate` before starting the app** (mod-auth `202612250001`, two columns of `auth_sessions`). Without
   them the boot stops: "the column auth_sessions.auth_method is missing: run migrate (mod-auth 202612250001)".
   Sessions of before keep working, with `auth_method` and `authenticated_at` as `None`.
2. **Deploy the worker before the web.** An old worker does not know the `login` request of the job
   `auth.link_request`.
3. **Replace `rwfw_core::auth::create_session` with `mod_auth::entry::enter`** where the app creates a session,
   so the session says how it started. `create_session` still works and records `other`.
4. **A `match` on `mod_auth::tokens::Purpose`, `mod_auth::config::LinkKind` or `mod_auth::jobs::Request` needs a
   `_` arm**: they are `#[non_exhaustive]` now and have new variants. `mod_auth::pages::Again` has `Login`.
5. **Handle `LinkError::TooMany`.** The fourth invite of an account in 24 hours is refused, with and without
   `password_login`: an app with a "send again" button shows a message for it.
6. **Code that builds `mod_auth::mail::Invite`** adds `signs_in` and `from`; `mail::SsoOnly` takes `link`, and a
   `config::Links` built field by field takes `login` and `invite`. An `accounts::Proof` takes `other_way_in`
   (`..Proof::default()` covers it) and has no `keep_provider`, an `accounts::Identity` takes `email`, and
   `sso::resolve` takes the token of the browser's session in place of the user's id.
7. **An app that copied mod-auth into its tree** copies the migration of the two columns too.
8. **Tests of the app that create `auth_sessions` by hand** need the columns `auth_method` and
   `authenticated_at` in the table they create.
9. **`rwfw-core` no longer depends on `axum-extra` and `tower-sessions`, and `rwfw-shared` no longer depends on
   `chrono` and `serde_json`.** An app that used one of them through these crates declares the dependency.
10. **`rwfw agents sync`** updates the skill `rwfw-auth`.

For an app that turns `login_link` on:

- A sign-in without a `return_to` goes to `/home`: the app has that route.
- An app's own `auth/login` template adds the link, with `loginLink` in its context.
- A desktop shell made by an earlier `rwfw new app --tauri` adds `.with_override("auth.login_link", false)?`
  to its `main.rs`.

## 0.1.0-alpha.32 → 0.1.0-alpha.33

### Authorization by resource (R33)

Authorization by resource is additive: the migration of `rwfw_memberships` is a core one, and no app has to
change.

1. **Run `migrate`** (`202612240001_create_rwfw_memberships`).
2. **`rwfw agents sync`** updates the skill `rwfw-auth`.

For an app that adopts it ("Authorization by resource" in `rwfw docs auth`):

- **An app with roles on a project.** Moves the role on a project (with the groups), the inheritance from the
  organization (owner and administrator), the cuts of state and of membership (to `refine` and `refine_sql`) and the
  404 of the children. The hand-written filters become `filter`, and their comparison becomes
  `assert_filter_matches`. The token, the reach of a restricted token and the request link stay in the app
  until R35 and R34.
- **An app whose members have a status.** Declare the table of members with `.active("status", &["active"])`. An
  `admin` role of the resource is not the global `admin`. The check does not lock the row: where the app serializes
  the writes of a resource, lock first and check with `fresh()` inside the transaction.

### Messages by locale and error pages (R38)

**Without `app.locale` the texts are the ones of before** ([docs/I18N.md](docs/I18N.md)).

1. **A browser gets an HTML page for an error**, where it got JSON or plain text: an `AppError`, the CSRF refusal, a
   body over the limit, a 404 and a 405 of the router. `app.error_pages: false` keeps the answers of before. An app's
   own layers in `map_router` still receive the JSON and the text, so they keep working; one that only rebuilt the
   errors as pages can be replaced by `errors/<status>.html.j2`, whose context has `back` for a "go back" button. A
   test that sends `Accept: text/html` and reads the JSON of an error reads the page now.
2. **The JSON of an error has `code`.** A test that compares the whole body adds the field. The CSRF refusal of a
   request that wants JSON (`Accept: application/json`, with a form body or none) was `text/plain` and is now
   `{"error": .., "code": "csrf"}`: code that looks for a body that starts with `CSRF` reads `code` there.
3. **A template variable, prop, macro or import named `t` hides the function `t()`.** Rename it: the boot reads each
   `t("...")` of a template as a key of the catalog, and stops at one it does not find.
4. **`app.locale` is now read.** A value that is not a BCP 47 tag stops the boot. Every `.yaml` and `.yml` file of
   the app's `web/locales`, of `web/locales` next to the executable and of each module's `web/locales` is a catalog,
   named after its locale; another file there with that extension, or one that does not read as a catalog, stops the
   boot. The keys of a module's start with the module's name.
5. **A validation `message` that looks like a key** (`a.b_c`: lowercase, digits, `_` and dots, no space) is looked up
   in the catalog, and is no longer shown as it is. Write the text in the catalog, or change the message.
6. **An app with its own i18n on the shared props** moves the choice of the language to `RwfwApp::locale`, with
   the cookie in `from_request` and the user's saved language in `for_user`. A middleware that changes only the
   `locale` prop is not followed by `t()` in Rust, and logs a warning.
7. **Code that calls mod-auth's use cases directly** gets keys (`auth.errors.*`) in the map of
   `AppError::Validation`. The response translates them; code that reads the map itself translates them
   (`i18n::translate_errors`, inside a request or a `Locale::scope`).
8. **Copies of mod-auth's pages and mails in the app** (`web/templates/auth/`), such as the ones from before
   alpha.24, keep their English text until they are deleted or changed to use `t()`.
9. **To get Portuguese**, set `app.locale: pt-BR`. The app's own layouts stay as they are (write
   `<html lang="{{ locale }}">`); an app that replaced rwfw's English sentences by matching them deletes that and
   overrides keys in `web/locales/pt-BR.yaml`. A generated app and `rwfw generate scaffold` now come with `en`
   and `pt-BR` catalogs.
10. **A `Mailable` sent by a notification** (`MailOut::mailable`) without a `locale()` of its own now goes in the
    language of `Recipient::locale(..)`, which only reached `MailTo::locale()` before: with `pt-BR` it looks for
    `<base>.pt-BR.html.j2` first and gets `Content-Language`.
11. **An app that compiles its templates into the binary** (`RwfwApp::template_embed`) and starts to use `t()` in them
    compiles its catalogs too. Without it the binary, away from `web/`, stops at boot with `message catalog check
    failed`. Use a `rust-embed` struct over `web/locales`, `cargo:rerun-if-changed=web/locales` in the `build.rs`, and:

    ```rust
    app.locale_embed(TemplateEmbed::new(
        |name| Locales::get(name).map(|file| file.data),
        || Locales::iter().collect(),
    ))
    ```
12. **`mod_auth::jobs::LinkRequest`** has a new public field, `locale: Option<String>`, the language of who asked. Code
    that builds it with a struct literal adds `locale: None`, or uses `LinkRequest::new`. Jobs already in the queue are
    still read.
13. **`rwfw agents sync`** updates the skills `rwfw-frontend`, `rwfw-mail` and `rwfw-module`.

## 0.1.0-alpha.31 → 0.1.0-alpha.32

1. **Tests with an absolute URL.** `app.get("http://a.example.com/x")` now sends `a.example.com` as `Host`, so an app
   with `RwfwApp::host(..)` or `app_host(..)` answers from that host's router, or with a 421. A test that wants the app
   uses the path alone, or keeps the URL and adds `.header("host", "localhost")`.

Nothing else to change. `database.statement_timeout_ms` is new and off until an app sets it ([docs/SQL.md](docs/SQL.md)).

## 0.1.0-alpha.30 → 0.1.0-alpha.31

1. **`App::router()` returns `Router`**, owned, as it serves, instead of `&Router`. Code that called
   `app.router().clone()` compiles as before; code that kept the reference takes the value.
2. **`map_router` with `host(..)` or `app_host(..)`:** what it adds now stays on the app's hosts. An app that relied
   on a route of `map_router` answering on another host adds it to that host's router.
3. **Components.** A component's `:attr="expr"` now reads the page's variables, never a prop of the same component
declared before it (CHANGELOG, "Fixed"). A page that, by chance, relied on the old reading (`:label="title"` meant
to read the component's own `title`) passes the value itself.

## 0.1.0-alpha.29 → 0.1.0-alpha.30

1. **Run `migrate`.** Two core migrations: `202612230001_add_job_chains_and_batches` (the `chain`, `batch_id` and
   `batch_counted` columns of `rwfw_jobs` and the table `rwfw_job_batches`) and `202612230002_add_shown_to_rwfw_flash`.
   Without the first, the worker does not start ("run the app's `migrate`"). Without the second, a new binary reads
   the flash as before, and loses the flash on the refresh of a live page until `migrate` runs.
2. **Stop every alpha.29 worker before the first `chain_in` or `batch_in`.** A worker that does not know chains
   completes a step without enqueuing the next, and the maintenance counts that as a failure. A rollback to
   alpha.29 loses the chains in flight. An app that does not use chains or batches has nothing else to do.
3. **`AppConfig::security()` returns `anyhow::Result<SecurityConfig>`.** A caller adds `?`. A `security:` section
   with a key of the wrong type now stops the boot, with the error and the field, where it used to run with the
   defaults and drop the configured CSP and HSTS: read the log of the first boot.
4. **CSRF.** Only `/auth/sso/` is outside the check. An app that relied on `/sso/` anywhere in a path to skip it
   sends the token now.
5. **A template error in production is a plain 500.** The detail is in the log; only in development the page
   shows it. A test or an app that read the detail from the page outside development reads the log.
6. **An app that overrides `components/stream`** passes on the `flash` attribute, from the shared prop
   `rwfw_flash_key`, to `<rwfw-stream>`; without it the refresh of that page does not bring the flash back.
7. **`enqueue_many_in` checks the tenant.** On Postgres, a set of plain jobs made from a transaction with a tenant
   now refuses a job whose scope has another tenant (`QueueError::TenantMismatch`), as `enqueue_in` always did.
   An app that hit this was enqueueing jobs outside their tenant: give them the transaction's scope.
8. **`rwfw agents sync`** updates the skill `rwfw-jobs`, which now has chains and batches.

## 0.1.0-alpha.28 → 0.1.0-alpha.29

1. **Tests of jobs on Postgres.** `app.jobs().run_due()`, `drain()` and `perform(..)` now run each job in its
   transaction, as the worker does (TESTING.md, "Jobs"). A test that read what a failed job wrote finds nothing
   now, as in production: assert on the outcome (`retrying()`, `dead()`) instead. The scope's settings are in
   the job's transaction, as in production, and the app's row-level security policies read them. A test that
   started a worker with `start_worker()` only to get the transaction can use `drain()`. SQLite does not change.

Storage ([docs/STORAGE.md](docs/STORAGE.md), `rwfw docs storage`). **An app without a `storage:` section changes
nothing:** no route, no table read, no worker. The steps below turn it on; steps 6 and 8 reach every app.

2. **Turn storage on** (optional): add the section to `config/default.yaml`, with a `local` disk, and only what
   changes to `production.yaml`:

   ```yaml
   storage:
     default: files
     disks:
       files:
         driver: local
         root: storage/files
   ```

   A `production.yaml` that turns the disk into S3 gives only the S3 keys: the `root` that comes from
   `default.yaml` is dropped. An S3 disk (`driver: s3`, `bucket`, `region`, and `endpoint` for R2 or MinIO)
   needs the cargo feature in the app's `Cargo.toml`, `rwfw-core = { .., features = ["s3"] }`, and the two
   credential variables (`AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`, or the names `access_key_id_env` and
   `secret_access_key_env` give) in the web and in the worker. `driver: memory` only boots in `development`
   and `test`. In production the boot also needs `RWFW_SECRET_KEY`, since it signs the URLs and the tickets.
3. **Run `migrate`.** The core migration `202612220002_create_rwfw_storage` creates `rwfw_storage_pending` and
   `rwfw_storage_disks`. Until it runs, an app with the section logs an `error` at the boot, and `put`,
   `direct_upload` and `Form` fail with `StorageError::Database` telling to run `migrate`.
4. **The worker.** The storage's maintenance runs in the worker, which now starts even when the app has no job.
   An app whose `main.rs` does not start the worker (it builds the router and serves it itself, UPGRADING
   0.1.0-alpha.20) stops at the boot unless `role: web`; a desktop app calls `attach_app` and not `attach`.
5. **A volume for a `local` root in a container.** The web and the worker mount the same one at the `root`
   (`/var/lib/app/files` in `production.yaml`). A root in the container's layer stops the boot in production
   (`ephemeral: true` allows it, and the files go with the next deploy), and so does a folder that is not the
   one the other roles see. Add `/storage/` to `.gitignore` for the development folder. `rwfw new app` now
   writes a `config/default.yaml` with the section commented (a `local` disk on `storage/files`), the swap to
   S3 commented in `production.yaml`, the volume commented in `compose.yaml` (on `/app/storage`, the image's
   `storage/files`) and the `.gitignore` line; an app already generated adds them by hand. The tests read
   `config/default.yaml` and `config/test.yaml`, so a section only in `development.yaml` leaves the tests
   without storage.
6. **`AppError` has three new variants:** `Conflict` (409), `BadGateway` (502) and `PayloadTooLarge` (413).
   `AppError` is `#[non_exhaustive]`, so every `match` of the app on it already has a `_` arm and still
   compiles; the three now fall into it. Where the app maps `AppError` itself (to another response, to a log
   line, to an error page), add an arm for each. A handler that returns the error keeps working: the framework
   answers 409, 502 (the body says only `Bad gateway`) and 413.
7. **The bucket's CORS**, for the direct upload (`direct_upload: true` on an S3 disk): allow `PUT` from the
   app's origin, with `content-type`, `content-disposition` and `if-none-match` as headers (the JSON is in
   STORAGE.md, "Direct upload"). The framework adds the bucket's origin to the `connect-src` of the CSP by
   itself. On AWS, add a lifecycle rule `AbortIncompleteMultipartUpload`. Then `rwfw storage check`, which
   sends the preflight and fails with what the bucket answered.
8. **CSRF of a multipart form.** A `multipart/form-data` form posted without Turbo used to be a 403 and now
   passes with the `_csrf` field as its first part (the forms the framework writes have it at the top). Nothing
   that passed stops passing. A test that sent the field by hand uses `.csrf_in_body()` now.
9. **A module named `storage`** that reads the section `storage` with `module_config` takes another name: the
   section belongs to the core. A component `components/upload/` of the app replaces the framework's
   `<x-upload>`.
10. **The agent skills**: `rwfw agents sync` writes the new `rwfw-storage`.

## 0.1.0-alpha.27 → 0.1.0-alpha.28

Notifications, in the bell and by mail ([docs/NOTIFICATIONS.md](docs/NOTIFICATIONS.md), `rwfw docs
notifications`). An app without a notification keeps working as it was; the changes below reach some apps
anyway.

1. **Run `migrate`.** The core migration `202612220001_create_rwfw_notifications` creates
   `rwfw_notifications`, `rwfw_notification_marks` and `rwfw_notification_prefs`. Until it runs, an app with a
   notification logs an `error` at the boot and `send_in` refuses with `NotifyError::NotMigrated`; an app
   without one depends on nothing there.
2. **The bell in the layout** (optional): put `<x-bell />` by the user's name in `layouts/app.html.j2`, as
   `rwfw new app` now does (`<x-bell class="rwfw-bell-up rwfw-bell-start" />` at the bottom of a sidebar). It
   renders nothing until a notification has `to_database`. An app that already has a component `bell` keeps its
   own: rename it to use the framework's.
3. **A job named `notification:..`** no longer compiles: the prefix belongs to the notifications' jobs. Rename
   it once the queue has run the jobs of the old name.
4. **`<x-stream frame="..">`** now reloads that `turbo-frame` alone instead of the page (STREAMS.md, "Frames").
   An `<x-stream>` that passed an attribute `frame` for another reason drops it.
5. **mod-demo**, for an app that registers it: `ExportDemo` and `ExportFinished` gain `user: Option<Uuid>` (a
   struct literal adds `user: None`); the queued listener `demo.export_ready_mail` is gone, and its jobs still in a
   queue end as unknown names; the Mailable `demo.export_ready` is `sensitive`. The page `/demo/notifications` is
   new.
6. **The config section `notifications`** belongs to the core (`keep_days`, `bell_items`, `max_recipients` and
   `deliver`, NOTIFICATIONS.md "Configuration"). A module named `notifications` that reads a section of that name
   with `module_config` takes another name.
7. **The connections**: once a notification has `to_database` and the layout has `<x-bell />`, every signed-in
   tab opens an SSE connection, also on a page with no `<x-stream>`. It counts in `streams.max_per_user`, and the
   proxy needs the SSE settings of `rwfw docs distribution`.
8. **The agent skills**: `rwfw agents sync` writes the new `rwfw-notifications`.

To move a notice the app sends by hand onto a notification (optional):

1. **The type**, in the module's `src/notifications.rs`, with the data the old code had (ids, the number):
   `#[notification(name = "billing.payment_failed", mandatory)]` for what the user must get, plus `via`,
   `to_database` for the bell and `to_mail` for the mail. A Mailable the app already has stays: `to_mail` returns
   `MailOut::mailable(Receipt { to: to.address().clone(), .. })`, and the Mailable is `sensitive` when the
   notification is.
2. **The recipients**: `Recipient::user(user.id)` for an account, `Recipient::email(address)` for someone
   without one (a fiscal contact, an invited e-mail), and `.mail_to(address)` for a notice about the account
   itself (password or e-mail changed), so it goes to the address of the moment.
3. **The send** replaces the `state.mail.send_in(..)` next to the fact: `state.notify.send_in(&db, to, n)`, in
   the same transaction. Sending to every admin of an account is one call with their recipients.
4. **The tests**: `app.notifications().assert_notified::<N>(to).await`, and the user created with `UserFactory`.

## 0.1.0-alpha.26 → 0.1.0-alpha.27

Sockets for devices and their presence ([docs/SOCKETS.md](docs/SOCKETS.md), `rwfw docs sockets`). An app that
opens no socket keeps working as it was; the changes below reach some apps anyway.

1. **Run `migrate`.** The core migration `202612210001_create_rwfw_presence` creates `rwfw_presence`. Until it
   runs, the boot logs the pending core migration and a route with `.presence(..)` answers 500 ("the
   rwfw_presence table is missing: run the app's migrate command"); nothing else depends on it.
2. **`streams.max_total: auto` is no longer 1** for an app whose channels are all `rules::nobody` (a
   `streams::Data` route, say): it is 80% of the open files, as for any other app, and the boot raises the
   soft `RLIMIT_NOFILE`. An app that relied on the single slot sets `streams.max_total` to the number it
   wants.
3. **New dependencies.** `rwfw-core` builds axum's `ws` feature and `tungstenite`; an app that vendors its
   crates (`cargo vendor`) vendors again.
4. **The shutdown waits for the sockets**, up to `streams.socket_drain_secs` + 2 s (7 s by default), after the
   bus closes. A container's stop timeout already above `jobs.shutdown_secs` needs nothing.
5. **mod-demo**, for an app that registers it: run `migrate` (`demo_devices` and `demo_device_jobs`); it adds
   the page `/demo/devices` and the route `GET /api/demo/devices/socket`.
6. **The agent skills**: `rwfw agents sync` writes the new `rwfw-sockets`.

To move a device hub onto `streams::Socket` (optional):

1. **The route**, after the app's extractor that authenticates the device, in `api_routes`:

   ```rust
   socket
       .channels([channel!("wired.devices.{id}", id)?])
       .key(format!("device:{id}"))
       .presence([channel!("wired.workspaces.{ws}", ws = device.workspace_id)?])
       .with(device)
       .on("wired.pending", pending)
       .on("wired.done", done)
       .recheck(move |state| async move { DeviceRepository::new(state.db.clone()).is_active(id).await })
       .response()
   ```
2. **The calls** replace the hub's message types: each is an `async fn(Call<Device>, T) -> Result<O,
   AppError>` that writes through `call.db()` and is idempotent by its data's id.
3. **What the hub kept in memory goes**: the registry of connections in a static, the heartbeat that wrote
   presence, the code that sent a task to a socket. A task is a row plus `publish_in` on the device's channel,
   and `state.streams.connected(&db, &key)` tells the user whether the device was there; the client calls
   `pending` on each `open` and `resync`.
4. **Revocation** calls `streams::recheck_key(&state.bus, &db, &key)` in the transaction that revokes.
5. **The page** listens with `<x-stream>` on the presence channel and reads `state.streams.online_keys(..)`.
6. **The proxy** passes the upgrade on the socket's location ([docs/DISTRIBUTION.md](docs/DISTRIBUTION.md),
   "Sockets behind a proxy").
7. **The tests** use `app.socket(path)` and `app.streams().sweep()`.

## 0.1.0-alpha.25 → 0.1.0-alpha.26

Events, their listeners and the blocks of a live page ([docs/EVENTS.md](docs/EVENTS.md), `rwfw docs events`).
An app that dispatches no event and has no `block` keeps working as it was; the changes below reach some apps
anyway.

1. **`Vary` has two values.** Every `View` answer has `Vary: Turbo-Frame` and `Vary: X-Rwfw-Block`. A test that
   reads `headers.get("vary")` still sees `Turbo-Frame`; one that collects every `Vary` sees both.
2. **A live page's refresh is `no-store`.** The answer to a request with `X-Rwfw-Refresh` or `X-Rwfw-Block`
   has `Cache-Control: private, no-store`, whatever the handler set. Nothing to change.
3. **The `rwfw-refresh` data** may be `{"c":[..]}` instead of `1`. Only code that read the stream by hand
   sees it; `stream.js` and `streams::Data` need nothing.
4. **`listener:` is a reserved job name.** A `#[job(name = "listener:..")]` stops compiling: rename the job
   (and its queued rows, which would end as `unknown_kind`).
5. **The first queued listener needs a worker.** It registers a job, so an app that had no job and whose
   `main.rs` does not start through `rwfw_core::process::run` refuses to start: "jobs are registered, but
   nothing in this process can run them" (UPGRADING, 0.1.0-alpha.20; `role: web` when another process runs
   them).
6. **mod-demo**, for an app that registers it: run `migrate` (`demo_exports.finished_at`). The mail
   `demo.export_ready` now goes from the job `listener:demo.export_ready_mail`, one job later.
7. **The blog**, for an app that copied it: the list's posts are the block `posts`, and the new channel
   `blog.posts.{post_id}` is declared in its `channels.rs`.

To move a follow-up into an event (optional):

1. **The event** in the module's `src/events.rs`, with the channels of the pages that show it:

   ```rust
   #[derive(Event, Serialize, Deserialize)]
   #[event(broadcast = "shop.orders.{order_id}", id = order_id)]
   pub struct OrderShipped {
       pub order_id: i64,
   }
   ```
2. **The handler** writes and dispatches on the same connection, in place of its `publish_in` and of the
   calls that came after the write: `state.dispatch(&db, OrderShipped { order_id }).await?`.
3. **The follow-ups** become listeners in `src/listeners.rs`: what writes to the database runs in the
   transaction (`#[listener(name = "..")]`, through `ctx.db()`); a mail or a call outside is queued
   (`#[listener(queued, name = "..")]`). Declare both files in `lib.rs` (`pub mod events; pub mod
   listeners;`).
4. **The tests** assert the event with `app.events().assert_dispatched_where::<OrderShipped>(..)` and run the
   queued listeners with `app.jobs().drain()`.

To refresh one block of a live page (optional): wrap the live part in a block that is one element whose `id`
is the block's name, and give the stream `block="name"` ([docs/STREAMS.md](docs/STREAMS.md), "Blocks"):

```jinja
{% block posts %}<div id="posts">..</div>{% endblock %}
<x-stream :channel="channel('blog.posts')" block="posts" />
```

## 0.1.0-alpha.24 → 0.1.0-alpha.25

Live pages: `channels.rs`, `<x-stream>` and one SSE endpoint ([docs/STREAMS.md](docs/STREAMS.md), `rwfw docs
streams`). An app that declares no channel keeps working as it was; the changes below reach some apps anyway.

1. **`rwfw_core::auth::delete_session` returns the user id** of the session it deleted,
   `anyhow::Result<Option<Uuid>>`. A call followed by `?;` compiles as before; code that returns its result
   from a function of `anyhow::Result<()>` adds `.map(|_| ())`.
2. **The logout publishes `auth.signed_out`** on the bus, with the user's id. `auth.sessions_revoked` keeps its
   meaning. Nothing to change, unless the app already uses a channel of that name for something else.
3. **`components/stream/index.html.j2` is the framework's `<x-stream>`.** An app that has a component of that
   name overrides it: rename the app's, unless it means to replace `<x-stream>`.
4. **mod-demo**, for an app that registers it or copied its export: run `migrate` (the table `demo_exports`);
   `POST /demo/export` now answers 303 to `/demo/exports/{id}` instead of 202 with JSON, and the job's progress
   goes out on `demo.exports.{id}` instead of `demo.export`.
5. **The blog** lost `GET /blog/posts/stream` and `blog::POSTS_CHANNEL`. An app that copied the blog's
   hand-written stream can keep it, or move to `<x-stream>` as below.
6. **The livereload (optional).** The new `dev-livereload.js` reloads only when the server's generation
   changed and closes after the tab is hidden, so a window holds one connection less. To take it, copy
   `crates/rwfw-cli/template-assets/rwfw-app/web/assets/dev-livereload.js` over
   `crates/app/web/assets/dev-livereload.js`. The old script keeps working.

To make a page live:

1. **The layout's metas.** The refresh keeps the scroll and the fields only with both, which the layouts of
   `rwfw new app` have:

   ```html
   <meta name="turbo-refresh-method" content="morph">
   <meta name="turbo-refresh-scroll" content="preserve">
   ```

   A `<turbo-frame src>` on a live page needs `refresh="morph"`, or a refresh puts it back to the page's HTML.
2. **Declare the channel** in the module's `src/channels.rs` and hand it over in the `impl Module` (`rwfw new
   module` writes both for a new module):

   ```rust
   // src/channels.rs
   use rwfw_core::streams::{Channels, rules};

   pub fn declare(c: &mut Channels) {
       c.channel("shop.orders.{id}", rules::can("shop.orders.view"));
   }
   ```

   ```rust
   // src/lib.rs, in `impl Module`
   fn channels(&self, c: &mut rwfw_core::streams::Channels) {
       channels::declare(c)
   }
   ```

   The rule is the authorization, not the name: a channel of one person's data checks the owner
   ([docs/STREAMS.md](docs/STREAMS.md), "Channels and rules").
3. **The page** listens: `<x-stream :channel="channel('shop.orders.{id}', id=order.id)" />`.
4. **Publish after the write**, with `channel!`: `publish_in(&db, ..)` in the transaction,
   `publish(..)` after a write through `state.db`. A GET never publishes on a channel its own page listens to.

   ```rust
   state.bus
       .publish_in(&db, Message::new(rwfw_core::channel!("shop.orders.{id}", id = order.id)?, order.id))
       .await?;
   ```
5. **Code that changes someone's access** (a role, a permission, a deactivation) calls
   `rwfw_core::streams::recheck_user(&state.bus, &db, user_id)` in the same transaction, or `recheck_all`, so
   open pages check their rules within 2 s instead of at the next periodic check.
6. **`RWFW_SECRET_KEY` in production.** With a channel that is not `nobody`, a server whose `env` is
   `production` (or another declared `env` other than `development` and `test`) does not boot without the
   secret. Without a declared `env`, the key is random per process: each restart reloads the open pages once,
   and two instances refuse each other's tokens.
7. **The proxy and the service.** Behind nginx, on `/__rwfw/stream`: `proxy_buffering off`,
   `proxy_read_timeout` above 15 s, `proxy_set_header Host $host` (the origin check compares it), a
   `large_client_header_buffers` that fits the URL, and `http2 on;`. In the systemd unit, `LimitNOFILE`
   ([docs/DISTRIBUTION.md](docs/DISTRIBUTION.md)).
8. **A hand-written SSE route** (as the blog had) can go: the page's `<x-stream>` and the `publish` replace
   it. A client outside the browser that polled moves to `rwfw_core::streams::Data` behind its own
   authentication ([docs/STREAMS.md](docs/STREAMS.md), "Outside the browser").

## 0.1.0-alpha.23 → 0.1.0-alpha.24

mod-auth mails links: password reset, invites, the confirmation of the email and its change
([docs/AUTH.md](docs/AUTH.md), "Links by mail"). All four are off until the config turns them on, but some
changes reach every app.

1. **Run `migrate` before this version serves.** mod-auth's migration `202612180001` adds
   `auth_users.email_verified_at` and `credentials_changed_at` and makes `auth_tokens`; without them the
   boot stops with "the column auth_users.email_verified_at is missing: run migrate (mod-auth
   202612180001)". `202612180002` builds an index on `lower(email)`; on Postgres it runs
   `CONCURRENTLY`, outside a transaction, so writes go on meanwhile. A build that fails leaves an
   `INVALID` index: `DROP INDEX CONCURRENTLY auth_users_email_lower;` and run `migrate` again.
2. **An `auth:` section that does not read now stops the boot**, with the key in the message. It used to
   turn the sign-in routes off and log `Invalid auth config`: fix the key the message names.
3. **Emails are canonical.** Every email written gets its domain in canonical form (punycode,
   lowercase), and sign-in, sign-up, the reset and SSO look an email up by `rwfw_core::auth::email_key`.
   Two accounts whose emails differ only in case are then found only by the address exactly as stored:
   any other spelling finds neither (with a `warn`), and `rwfw auth create-admin` refuses the email. Find
   them before the deploy, and merge or rename one:

   ```sql
   SELECT lower(email), count(*) FROM auth_users GROUP BY lower(email) HAVING count(*) > 1;
   ```
4. **SSO links by the email only when the account cannot be someone else's** ([docs/SSO.md](docs/SSO.md)).
   The first sign-in by a provider of an old account that has a password and no mark answers once "An
   account already uses this email. Sign in with its password, then use Google again."; after that, the
   identity is linked. An app that signs in only by SSO has no password to offer: mark its old accounts with
   the SQL of step 7 before it turns the confirmation on. The OIDC `state` now needs the cookie of the
   browser that started the sign-in, so a sign-in started before the deploy fails once.

   **Even with the four switches off**, an old account that signs in only by SSO gets the mark at its first
   sign-in after the deploy, when the provider confirms the email. Getting the mark signs the account's
   other sessions out and writes `credentials_changed_at`, once: every other browser of that person, and
   the app's own tokens compared with it (step 6), sign in again. To avoid it, run the second SQL of step 7
   before the deploy.
5. **The copies of mod-auth's templates.** An app made by `rwfw new app` before this version has
   `crates/app/web/templates/auth/login.html.j2` and `register.html.j2`, which win over the module's. Delete
   them if they are unchanged: the module's pages come from its crate. A login of the app's own adds the
   link, which shows when the reset is on:

   ```jinja
   {% if passwordReset %}<a href="{{ route('/auth/password/forgot') }}">Forgot your password?</a>{% endif %}
   ```

   The pages of the links extend `layouts/auth.html.j2`, which shows the flash (`<x-flash :flash="flash" />`),
   and their URL carries a token, so the `<head>` of an app's own `layouts/base.html.j2` needs the line that
   keeps Turbo from caching a sensitive page, as the layouts of `rwfw new app` have:

   ```jinja
   {% if sensitive %}<meta name="turbo-cache-control" content="no-cache">{% endif %}
   ```
6. **Code that builds a `CurrentUser`** (tests, a device token, an API key) calls
   `CurrentUser::new(id, name, email)`, with `.roles(..)`, `.permissions(..)` and `.verified(..)`: the
   struct is `#[non_exhaustive]` and has `email_verified`. A user built from `find_user_by_id` goes through
   `rwfw_core::auth::admit(user, &state)`, and the app's own tokens issued before
   `rwfw_core::auth::credentials_changed_at(db, user_id)` are refused ([docs/AUTH.md](docs/AUTH.md),
   "Sessions, the event and the app's own tokens").

To turn the links on, as a new app does:

```yaml
auth:
  password_reset: true
  invites: true
  email_confirmation: required    # or optional
  email_change: true
```

7. **The accounts made before have no mark**: the migration does not guess. With the confirmation on, the
   process that runs the worker warns once per boot, "12 accounts with a password have no confirmed email:
   see UPGRADING", and in `required` those accounts are sent to the pending page at their next sign-in.
   Pick one, before turning it on:

   - every old account counts as confirmed:

     ```sql
     UPDATE auth_users SET email_verified_at = created_at WHERE email_verified_at IS NULL;
     ```
   - the accounts whose provider confirmed their email:

     ```sql
     UPDATE auth_users SET email_verified_at = created_at
     WHERE email_verified_at IS NULL
       AND EXISTS (SELECT 1 FROM auth_oauth_identities i
                   WHERE i.user_id = auth_users.id AND i.email_verified
                     AND lower(i.email) = lower(auth_users.email));
     ```
   - the accounts a table of the app already confirmed, such as `email_verifications.verified_at`:

     ```sql
     UPDATE auth_users SET email_verified_at =
         (SELECT max(v.verified_at) FROM email_verifications v WHERE v.user_id = auth_users.id)
     WHERE email_verified_at IS NULL
       AND EXISTS (SELECT 1 FROM email_verifications v
                   WHERE v.user_id = auth_users.id AND v.verified_at IS NOT NULL);
     ```
   - none: each person confirms through the pending page, and `rwfw auth confirm-email <email>` helps
     whoever does not get the mail.

   An app that ran with the confirmation `off` and turns it on later is in the same case: sign-up in `off`
   writes no mark. Run the SQL with the `search_path` the app uses, so `auth_users` is the app's; a table of
   the app in a schema of its own takes the schema in front (`accounts.email_verifications`). The first
   option also marks the addresses an open sign-up let someone take: where that matters, prefer a table that
   recorded a real confirmation, or none.
8. **What they need** (the boot stops without each): a mail transport in `mail.transports`, `app.url`,
   `RWFW_SECRET_KEY` in production, and a worker that serves the queue `mail` (0.1.0-alpha.23, step 6). Turn
   the four off where there is no mail, as the desktop does.
9. **Accounts the app makes for someone else** with a random password hash move to
   `mod_auth::accounts::create_without_password` and `mod_auth::links::send_invite`, which mails a link to
   set the password. The old ones the app knows were never used get the same: clear the hash (`UPDATE
   auth_users SET password_hash = NULL WHERE id IN (..)`) and send the invite.
10. **A desktop shell** made by `rwfw new app --tauri` reads the same `config/*.yaml`, and
    `attach_app` refuses a Mailable that is on. Turn the four off in its `main.rs`, as a new one does:

    ```rust
    let config = AppConfig::load()?
        .with_override("auth.password_reset", false)?
        .with_override("auth.invites", false)?
        .with_override("auth.email_confirmation", "off")?
        .with_override("auth.email_change", false)?;
    ```

    It also needs `src-tauri/icons/icon.png`, which `rwfw new app --tauri` did not write: copy the one of
    a new app, or the app's own.
11. **Turning a feature off later** kills its mails still in the queue, at the next maintenance.
12. **Use the CLI of the app's version** for `rwfw auth create-admin`, which runs in the CLI's binary. It now
    looks the account up by `email_key`, gives the mark to the account it creates or promotes with
    `--update-password`, and `--update-password` signs the account's sessions out.
13. **Drop the token paths from the proxy's logs**: `/auth/password/reset/*`, `/auth/email/confirm/*`,
    `/auth/email/change/*` and `/auth/email/revert/*` carry the token.
14. **A copy of mod-auth's tables** in another schema or another app (a fork of the module) adds the two
    columns and the table of `202612180001`.

Breaking changes in types:

- `CurrentUser` is `#[non_exhaustive]` and gains `email_verified`; its JSON and `SharedAuthUser` gain the
  field. In `required`, a user without the mark is a `PendingUser`, not a `CurrentUser`, in the request's
  extensions.
- `create_session`, `delete_session`, `find_user_by_id`, `ensure_admin_user`, `assign_role` and
  `user_count` take `&impl ConnectionTrait`: a `&DatabaseConnection` still compiles.
- `Layers` is `#[non_exhaustive]`: build it with `Layers::new`.
- mod-auth: `models::user::Model` and `ActiveModel` gain `email_verified_at`; `AuthConfig` gains fields and
  is `#[non_exhaustive]`; `OauthRepository::resolve_or_create_user` is gone (the callback calls
  `mod_auth::sso::resolve`); `UserRepository::find_by_email` and `RegisterUserUseCase::execute` look the
  email up by its key, and with the confirmation on sign-up goes through the worker instead.
- mod-auth's `return_to` (login, sign-up, the SSO start) refuses what `rwfw_core::flash::local_path`
  refuses, such as `/\evil.com` and `/%09/evil.com`.

## 0.1.0-alpha.22 → 0.1.0-alpha.23

Transactional mail arrives ([docs/MAIL.md](docs/MAIL.md)), and the old rate limiter leaves.

1. **Run `migrate` before this version serves.** The core migration `202612140002_create_rwfw_mails`
   makes the ledger. Without it, the boot logs an `error` and every send is refused.
2. **Remove `security.rate_limit`** from the config. With `enabled: true` left there, the boot stops: mod-auth
   limits sign-in by itself (`auth.login.*`, since 0.1.0-alpha.22). With `enabled: false`, the boot only
   warns. Code that used `RateLimiter` or `rate_limit_middleware` declares a limit and takes
   `route_layer(limits::layer(name, By::Ip))` ([docs/LIMITS.md](docs/LIMITS.md)).
3. **A job of your own named `mail:..`** needs another name: the prefix belongs to the Mailables, and the
   macro refuses it.
4. **A `mail:` section of the app's own** (settings it read with `module_config("mail")`) moves to
   another key. The boot reads `mail:` in every app, with or without a Mailable, and stops on a key it does
   not know.
5. Nothing else changes for an app without a Mailable: it gets no jobs and needs no mail config.

When the app adds its first Mailable:

6. **It has jobs:** the `main.rs` on `rwfw_core::process::run` (0.1.0-alpha.20) and a worker that serves the
   queue `mail` (the role `worker` or `all`). Give the queue its slots: `jobs.queues: { mail: 2 }`.
7. **Outside development, set a transport and `app.url`**, or the boot stops:

   ```yaml
   app:
     url: https://app.example.com
   mail:
     from: "My App <noreply@example.com>"
     transports:
       relay: { driver: smtp, host: smtp.example.com, username: apikey, password_env: SMTP_PASSWORD }
   ```

   The password variable must be set where the worker runs. In a staging that delivers for real, set
   `mail.redirect_to` or `mail.allow_domains`, or `mail.deliver: true` to mean it. `rwfw mail send-test --to
   you@example.com` checks the transport from the server.
8. **The module's `Cargo.toml`** needs `serde = { workspace = true }` (with `derive`), which modules
   generated before this version lack.
9. **Mailpit in development** (Postgres apps): copy the `mailpit` service of a new app's `compose.dev.yaml`
   and its `mail:` section of `config/development.yaml`. Without them, the declared development writes mail
   to the log.
10. **Deploy the workers before the web** in the release that brings a Mailable: a worker takes only the
   mails it knows, so the mail waits for a new worker.
11. **Move the home-made mail** (recommended): a synchronous `SmtpTransport`, a `tokio::spawn` with lettre, or
   a mail queue of the app's own becomes a Mailable; the compensation on failure becomes `failed`; an SMTP fake
   in tests becomes `app.mail()`.
12. **Desktop:** `rwfw_tauri::desktop::attach_app` refuses a binary with a Mailable for now.
13. **Replication:** a `FOR ALL TABLES` publication gets the ledger's rows, with addresses; leave
   `rwfw_mails` out.

Breaking changes in types:

- `AppState` has a new field, `mail`.
- `security.rate_limit` (`SecurityConfig::rate_limit`, `RateLimitConfig`), `rwfw_core::rate_limit`
  (`RateLimiter`, `rate_limit_middleware`) are gone.

## 0.1.0-alpha.21 → 0.1.0-alpha.22

The cache, rate limits and outbound budgets arrive ([docs/CACHE.md](docs/CACHE.md),
[docs/LIMITS.md](docs/LIMITS.md)), and mod-auth limits sign-in by default.

1. **Run `migrate` before this version serves.** The core migration
   `202612140001_create_rwfw_cache_and_limits` makes six tables and adds `rwfw_jobs.waits`, with a default:
   on Postgres it does not rewrite the table. Without it, mod-auth's sign-in answers 503 (its limits by email
   fail closed), the cache stores nothing and the budgets refuse. The boot logs "core migrations pending
   (..): run `migrate` before serving this version" until it runs.
2. **Check the proxy.** The limits count by the client's address. Behind Traefik or nginx on a private
   network it works as it is; behind a proxy or a load balancer with a public address (Cloudflare, a cloud
   LB), set `server.trusted_proxies` to its ranges, or every client shares the proxy's address. After the
   deploy, `/health` shows `"client_ip": {"socket": n, "forwarded": n, "unknown": n}`: an `unknown` that
   grows, or the log "X-Forwarded-For from .. ignored", means the setting is missing. Behind nginx, pass the
   header: `proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;`. Rootless Docker and Kubernetes
   with `externalTrafficPolicy: Cluster` hide the client ([docs/DISTRIBUTION.md](docs/DISTRIBUTION.md)).
3. **Serve with `rwfw_core::process::run`** (the `main.rs` of 0.1.0-alpha.20), which passes the socket's
   address. A server without `ConnectInfo<SocketAddr>` makes every client unknown.
4. **mod-auth's limits** are on: sign-in 20 a minute per address, 5 attempts per 15 minutes per email and
   address, 100 an hour per email; sign-up 10 per 15 minutes per address; SSO 30 a minute per address.
   Change or turn one off in the config:

   ```yaml
   limits:
     rates:
       "auth.login.ip": { limit: 50 }
       "auth.register.ip": { enabled: false }
   ```

5. **Test suites** that sign in many times meet them: every request of `TestApp` comes from `192.0.2.10`.
   Turn the limit off for that test, or vary the address:

   ```rust
   let app = TestApp::builder()
       .config("limits.rates.auth.login.email_ip.enabled", false)
       .boot(build_router, run_migrations)
       .await;
   app.post("/auth/login").from_ip("198.51.100.7").form(&input).await;
   ```

6. **`security.rate_limit` is deprecated** and goes away in 0.1.0-alpha.23, with `RateLimiter` and
   `rate_limit_middleware`. Until then `enabled: true` declares the limit `rwfw.security.auth` on `/auth/*`,
   and it behaves differently: it counts by the real client address across instances (not per process by the
   first `X-Forwarded-For` item), by GCRA (up to 2N − 1 in the first window, not N in any window), and answers
   a JSON 429 with `Retry-After`, the browser's `GET /auth/login` included. mod-auth's own limits cover
   sign-in: remove the section. A route that used `RateLimiter` directly declares a limit and takes
   `route_layer(limits::layer(name, By::Ip))`. A build with `-D warnings` needs `#[allow(deprecated)]` on that
   use until it moves.
7. **`RWFW_SECRET_KEY` is read now,** besides `RWFW__SECRET_KEY`. An app that set it expecting it to work
   signs its reactive tokens with it from now on, and the tokens issued before stop working (a page reload
   fixes it). Both set with different values stop the boot, and so does an empty `RWFW__SECRET_KEY` beside
   it. Set one in production: the sensitive limit keys (addresses, emails) are an HMAC of it, and without it
   they are a plain SHA-256, which the boot warns about.
8. **Move the home-made pieces** where they fit (recommended): a `HashMap` with a time, or a table of
   fetched values, becomes `state.cache`; a counter table with `ON CONFLICT`, or a `blocked_until`, becomes a
   declared limit; a provider's rate, its `Retry-After` and a spend cap become a budget, and a job refused by
   one waits by itself.
9. **Connections:** on Postgres, the cache, the limits and the budgets open a pool of their own, up to
   `database.service_connections` (4) per instance, on first use. Count it against `max_connections`.
10. **Replication:** a `FOR ALL TABLES` publication (CDC) gets an event per counted request; leave out
   `rwfw_cache`, `rwfw_rate_limits`, `rwfw_budgets`, `rwfw_budget_slots`, `rwfw_budget_spend` and
   `rwfw_budget_reservations`.

Breaking changes in types:

- `AppError` is `#[non_exhaustive]`, with two new variants (`TooManyRequests`, `Unavailable`): a `match` on
  it outside RWFW needs a `_` arm.
- mod-auth's `AuthStrategy::authenticate` returns `Result<AuthResult, AuthError>`. A strategy of the app's
  own returns `AuthError::InvalidCredentials` for a wrong password and `AuthError::Infra(error)` (or `?` on an
  `AppError`, an `anyhow::Error` or a `DbErr`) for the rest; only the first counts as an attempt.
- `rust-version` is 1.95.

## 0.1.0-alpha.20 → 0.1.0-alpha.21

Schedules arrive ([docs/SCHEDULE.md](docs/SCHEDULE.md)). No app code breaks, but the migration has to run
before this version serves: until it does, every enqueue fails.

1. **Run `migrate` before this version serves.** The core migration `202612120001_create_rwfw_schedules`
   makes `rwfw_schedules` and adds three columns to `rwfw_jobs`, with defaults: on Postgres it does not
   rewrite the table. This version writes two of those columns on every enqueue, so until the migration
   runs:
   - every enqueue fails, and a request that enqueues answers 500 (`column "schedule" of relation
     "rwfw_jobs" does not exist`);
   - a worker of this version refuses to start.

   The entrypoint that `rwfw new` generates migrates when the container starts (`RWFW_RUN_MIGRATIONS=1`),
   so a deploy where the new app container starts first is safe. With `RWFW_RUN_MIGRATIONS: "0"` on the
   service that serves, or with migrations run by a separate step after the deploy, run `migrate` before
   the new binary starts. The other order is safe: a binary of 0.1.0-alpha.20 runs against the migrated
   tables.
2. **Move periodic work to schedules** (recommended). A job that enqueues its next run, seeded in
   `on_worker`, becomes one line in the module's `schedule.rs`, and its `on_worker` seed goes:

   ```rust
   // crates/modules/accounts/src/schedule.rs
   use rwfw_core::schedule::{Schedule, Units};

   pub fn declare(s: &mut Schedule) {
       s.job(crate::jobs::Reconcile::default()).every(1.minutes());
   }

   // crates/modules/accounts/src/lib.rs, in `impl Module`
   fn schedule(&self, s: &mut rwfw_core::schedule::Schedule) {
       schedule::declare(s)
   }
   ```

   The tick job goes away: the scheduler enqueues the work directly, and `Overlap::Skip` does what the
   tick's `unique` did. Deploy the change in one step; for one deploy, the last tick and the first
   schedule may each enqueue the work once. A `tokio::spawn` loop in `build_app` moves the same way.
3. **With `database.runtime_role`** (row-level security), each scheduled type needs
   `#[job(unscoped = "why")]`: a scheduled job runs without a tenant. Work per tenant fans out from it.
4. **A cron with an hour, a day or a month needs a time zone:** `.tz("America/Sao_Paulo")` on the entry,
   or `schedule.timezone` in the config.
5. **Connections:** on Postgres, a worker with schedules opens one more control connection (3 instead of
   2). Count it against `max_connections`.
6. **Staging:** `schedule.disabled: [names]` in its config keeps what belongs to production from running
   there.

## 0.1.0-alpha.19 → 0.1.0-alpha.20

The job queue arrives ([docs/JOBS.md](docs/JOBS.md)). Nothing breaks for an app that registers no job,
except the two type changes at the end. The new `main.rs` is recommended for every app, because it
brings the graceful shutdown of HTTP, and required for one that registers a job.

1. **Run `migrate`.** The core migration `202612110001_create_rwfw_jobs` makes the job tables. A worker
   refuses to start without them.
2. **Move `main.rs` to `rwfw_core::process::run`, and add `build_app` to `lib.rs`:**

   ```rust
   // lib.rs: what build_router did, returning the App; build_router calls it.
   pub async fn build_app(config: AppConfig) -> anyhow::Result<rwfw_core::app::App> {
       let mut builder = rwfw_core::app::RwfwApp::new(config).web_root(/* as before */);
       for module in registered_modules() {
           builder = builder.module(module);
       }
       Ok(builder.build_app().await?.map_router(|router| router.route("/", get(root_redirect))))
   }

   pub async fn build_router(config: AppConfig) -> anyhow::Result<Router> {
       build_app(config).await?.into_router()
   }
   ```

   ```rust
   // main.rs
   #[tokio::main]
   async fn main() -> anyhow::Result<()> {
       rwfw_core::process::run(
           rwfw_core::process::Entry::new(my_app::build_app)
               .migrations(my_app::run_migrations)
               .modules(my_app::registered_modules),
       )
       .await
   }
   ```

   `process::run` loads the config, sets up the log, serves with `ConnectInfo<SocketAddr>` and passes
   `__rwfw` on, so `rwfw jobs ..` reaches the app. The `main`'s own arguments go to
   `.commands(my_app::run_command)`; a command that must run before the config loads stays in `main`,
   before the call. A `main` that keeps its own shape calls `rwfw_core::process::serve(app, role)` after
   `build_app`, and hands `__rwfw` to `rwfw_core::command::run`. Without one of them, the boot refuses
   when jobs are registered: "jobs are registered (..), but nothing in this process can run them".
3. **The image.** The entrypoint ends with `exec rwfw-app "$@"`, and the Dockerfile's runtime stage sets
   `ENV RWFW__JOBS__APP_NAME=<the app's package>`: in the image every binary is called `rwfw-app`, and
   the app's name is what tells two apps on one database apart.
4. **To split web and worker** (optional): `RWFW__ROLE=web` on the web service, and a `worker` service of
   the same image with `command: ["worker"]`, `RWFW_RUN_MIGRATIONS: "0"`, a `stop_grace_period` above
   `jobs.shutdown_secs` + 2 s, and `healthcheck: disable: true`: the worker opens no HTTP port, and an
   image's `HEALTHCHECK` would mark it unhealthy ([docs/DISTRIBUTION.md](docs/DISTRIBUTION.md)).
5. **Behind PgBouncer in transaction mode,** keep (or set) `bus.listen_url`; without it the worker polls
   every `jobs.poll_secs`.
6. **Hand-made workers** move one job type at a time, with the recipe of the guide. A worker that claimed
   with `unscoped` (the advice of 0.1.0-alpha.18) can stop: a `#[job]` runs with the scope stored in its
   row.
7. **A test server** that the app boots with `build_router` and a config that comes neither from
   `AppConfig::for_test` nor from `TestApp` refuses when the app registers jobs: give that config
   `role: web`.

Two type changes:

- `Scope::begin` returns `ScopedTransaction`, which derefs to `DatabaseTransaction`. Only code that
  names the type breaks: change it to `ScopedTransaction`, or let the type go.
- `AppState.broadcaster` is gone, as 0.1.0-alpha.19 announced: move to the bus with the section below.

`rwfw dev` now stops the app with SIGTERM to its process group, and waits 3 s before it kills it.

## 0.1.0-alpha.18 → 0.1.0-alpha.19

Nothing breaks for an app whose config has no `bus:` section of its own. That section is now RWFW's,
and optional; the boot refuses one with a key it does not know, so an app that kept settings of its own
under that name renames them. The bus opens no connection until something subscribes, except the probe
of `bus.listen_url` at boot when it is set. On Postgres, the first subscription opens one connection
more per instance, the listener's, outside the app's pool.

Two other changes:

- `AppState.broadcaster` still works, with a deprecation warning, and goes away in 0.1.0-alpha.20. A
  build with `-D warnings` turns the warning into an error where the app uses it.
- `TurboStream::render` now escapes `target` and `method`. The HTML changes only for a value with `&`,
  `"`, `'`, `<` or `>`. A value the app escaped itself gets escaped twice: pass it as it is.

### Move from `broadcaster` to the bus

The broadcaster carried HTML, rendered by the handler, to the pages open on the same process. The bus
carries a channel and an id to every instance, and each SSE stream renders the HTML for the person who
watches:

```rust
// Before: the HTML, to this process only.
let card = v.render_fragment("orders/_row", json!({ "order": order }));
let _ = state.broadcaster.send(TurboStream::new(TurboAction::Replace, "orders", card).render());

// After: the channel and the id, in the request's transaction.
state.bus.publish_in(&db, Message::new("orders", order.id)).await?;
```

The SSE route subscribes with `state.bus.subscribe(["orders"]).await?` before it answers, loads the
order of each message, renders the fragment with its own `View`, and refreshes the page on a
reconnection, on a gap and when the page's state has changed since it was rendered. The blog's
`posts/stream.rs` does all of it; `rwfw docs frontend`, "Real-time", walks through it. Write through
`ScopedDb` and publish with `publish_in(&db, ..)`; `publish` goes out at once, so after a write in a
transaction it would reach the other instances before the commit.

### Behind a transaction-mode PgBouncer: `bus.listen_url`

LISTEN needs a connection of its own to the primary, and a PgBouncer in transaction mode lends its
server connections to other clients between transactions. Without `bus.listen_url`, the LISTEN stays
on a server connection that PgBouncer then lends to other clients, and their requests fail on
notifications they did not ask for. Set it before anything subscribes:

```yaml
bus:
  listen_url: "postgres://app:secret@db-primary:5432/app"
```

The listener connects there with the app's `runtime_role`, when it has one. At boot, RWFW listens on
that URL, publishes a random value through `database.url` and waits 5 s for it: a read replica, another
server or another database fails the boot. Publishing still goes through the pooler.

A bus without `listen_url` behind such a pooler never hears its own ping: it stops, logs an `error` and
tries again every 10 minutes. A LISTEN it already left on a pooled connection stays until PgBouncer
recycles that connection: run `RECONNECT` in PgBouncer's admin console, or set
`server_reset_query_always = 1`. `rwfw docs bus` has the rest.

### Two apps or environments on one database: `bus.channel`

Every app on a database listens on `rwfw_bus` by default, so two apps (or staging and production) that
share a database hear each other's messages. Give each one its own channel, `[a-z0-9_]` up to 63 bytes:

```yaml
bus:
  channel: myapp_staging
```

Apps on different databases do not hear each other, even on one server, and keep the default.

## 0.1.0-alpha.17 → 0.1.0-alpha.18

Nothing breaks for an app that sets no `runtime_role` and protects no table. Two things change for every
app: the next `rwfw migrate` runs a core migration that adds the `rwfw_*` functions to `public`, and a
write that row-level security refuses is a 404 instead of a 500 (no app had row-level security).

### Act as a runtime role

On Postgres, add the role to `config/*.yaml`:

```yaml
database:
  runtime_role: myapp_runtime
```

A superuser login makes it, and gives it its grants, at boot. A login without `CREATEROLE` stops with the
SQL a database admin runs once: `CREATE ROLE myapp_runtime NOLOGIN NOINHERIT; GRANT myapp_runtime
TO <login>;`. Put it in `config/test.yaml` too, so the tests act as it.

### Protect the tables, one at a time

For each table with a tenant's rows:

1. a migration with `SELECT rwfw_protect('<table>', '<tenant column>');` in the Postgres body, not the
   SQLite one, and `rwfw_unprotect` in the down;
2. the resolver, once: `RwfwApp::new(config).scope(scope::from_path::<Uuid>("vault_id").check(member))`,
   `from_header`, `from_user`, or a `ScopeResolver` of the app;
3. `db: ScopedDb` instead of `state.db` in the handlers that touch the table;
4. `Scope::new().tenant(id).begin(&state.db)` in workers and commands, and `Scope::unscoped("why")` where
   they cross tenants (claiming jobs, an admin page, a webhook that finds the account);
5. a test with `assert_tenant_tables_protected(app.db(), &["vault_id"], &[])`.

The first `rwfw_protect` makes the role `<login>_unscoped`. A login without `CREATEROLE` stops there
with the SQL for an admin. A `UNIQUE (email)` on a protected table spans tenants; make it
`UNIQUE (vault_id, email)` where the value is per tenant.

An app that tests only on SQLite does not test the isolation: the database keeps tenants apart only on
Postgres. `rwfw docs tenancy` has the rest.

## 0.1.0-alpha.16 → 0.1.0-alpha.17

One break, for code that used `rwfw_core::query` (`SqlQuery`, `render_template`, `SearchColumn`,
`QueryParams`, `ListOfRecords`, `PaginationMeta` and the rest of the module), or the `queries` module of
`mod-auth` or `mod-blog`: they are gone, and no app known to us used them. An app that did keeps a copy in
its own code. `rwfw_core::pagination` does not change.

### Write raw SQL with `sql!`

`sql!` sends each value as a bind parameter, on both databases, and takes text only as `&'static str`:

```rust
use rwfw_core::sql;

let rows = sql!("SELECT id, name FROM shop_products WHERE account_id = {account_id} AND name = {name}")
    .all(&state.db)
    .await?;
```

`rwfw docs sql` has the rest, and the before and after of what apps write today: a `stmt()` of their
own, a copied `placeholder`, `$N` counted by hand in an optional `WHERE`, an `IN` built in a loop, a list
sent as JSON, `escape_sql` with `uuid_literal`, and a fragment per database. Move the SQL over a file at a
time; the old `Statement::from_sql_and_values` keeps working next to it. `?` on a `DbErr` in a handler now
gives `AppError`, so a `.map_err(|e| AppError::Internal(e.into()))` can go.

### Add the guard test

`rwfw new` writes `crates/app/tests/sql_guard.rs`; an older app writes it when its raw SQL is in `sql!`:

```rust
#[test]
fn sql_takes_values_as_parameters() {
    rwfw_core::testing::assert_sql_is_bound(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
}
```

It needs `rwfw-core` with the `testing` feature in the dev-dependencies of `crates/app`, as the other
tests do. Run it before the move to get the list of places: each line has the file and line of a
`format!` that builds SQL with a value, or of an `escape_sql`. What must stay as text, such as Postgres
DDL, gets a `// rwfw: raw sql: <reason>` comment right before the statement. An app with its own guard
tests over the SQL can let them go.

## 0.1.0-alpha.15 → 0.1.0-alpha.16

Nothing breaks. `rwfw migrate` works as before, the ledger gains two columns that accept null, and the
checksums are the same. Two changes of behavior:

- each migration runs in a transaction with its ledger row. A migration that must run outside one (Postgres
  refuses `CREATE INDEX CONCURRENTLY` and `VACUUM` in a transaction) needs `.without_transaction()`, and
  such a statement goes alone in its migration. A migration with its own `BEGIN`/`COMMIT` breaks: take them
  out;
- on Postgres, `migrate` takes an advisory lock, so replicas that boot together wait for each other instead
  of one failing on the ledger.

### rwfw migrate status and rollback

They run inside the app's binary, whose `main.rs` hands them to the core. An app made before this release
answers `rwfw migrate status` with "only knows `__rwfw migrate`". In `crates/app/src/main.rs`, replace the
`__rwfw` branch and the `run_rwfw_command` fn with:

```rust
let mut args = std::env::args().skip(1);
if args.next().as_deref() == Some("__rwfw") {
    let args: Vec<String> = args.collect();
    return rwfw_core::command::run(&args, &config, app::run_migrations, app::registered_modules)
        .await;
}
```

with the name of the app's lib crate in place of `app`. `run_migrations(&AppConfig)` is the fn the tests
already use; `registered_modules()` returns the modules (`Vec<Box<dyn Module>>`). An app that sorts its
modules for `migrate` keeps doing it in `run_migrations`.

### Give a migration its down (optional)

Next to `<version>_<name>.sql`, write `<version>_<name>.down.sql` with what undoes it, and add
`.down(include_str!("<version>_<name>.down.sql"))` to its entry. When SQLite needs other SQL, add
`.down_sqlite(include_str!(..))` too. The checksum does not change, so this works for a migration that ran.
A migration that changes data or creates an extension may stay without one; `rollback` refuses to cross it.

### Use the status in a readiness check (optional)

```rust
use rwfw_core::migration::{MigrationState, status};

let ready = status(&db, &modules)
    .await?
    .iter()
    .all(|migration| !matches!(migration.state, MigrationState::Pending | MigrationState::Changed));
```

### Take the down in an app with `.rwfw/templates`

An app with its own `migration.sql.tera` and no `migration.down.sql.tera` gets no down from the generators,
with a warning. Copy `migration.down.sql.tera` from a new app (`rwfw new app tmp`), or write one that drops
the table the app's `migration.sql.tera` creates.

## 0.1.0-alpha.14 → 0.1.0-alpha.15

Nothing breaks: factories come with the `testing` feature, and the generators change only what they write
from now on. What they write changes: the table of a new model is `<module>_<resource>`, without a schema,
with a SQLite migration next to the Postgres one.

### Use factories in a module (optional)

1. In the module's `Cargo.toml`:

   ```toml
   [features]
   testing = ["rwfw-core/testing"]
   ```

2. In the module's `src/lib.rs`, and the factories in `src/factories/` (`rwfw docs testing`,
   "Factories"):

   ```rust
   #[cfg(feature = "testing")]
   pub mod factories;
   ```

3. In the `Cargo.toml` of `crates/app`, so `cargo test` turns the feature on and `cargo build` does not:

   ```toml
   [dev-dependencies]
   mod-blog = { path = "../modules/blog", features = ["testing"] }
   ```

An app that writes its SQL by hand uses `#[factory(table = "...")]`; no entity is needed.
`UserFactory` writes to `auth_users` with the columns of mod-auth: a copy of mod-auth with other columns
needs a factory of its own.

### Take the new scaffold in an app with `.rwfw/templates`

`rwfw new` copies the generator's templates to `.rwfw/templates`, and the generator prefers them. An app
made before this release has the old `model.rs.tera` and `migration.sql.tera`, which name a schema per
module, and none of the new ones. The generator then writes no SQLite migration, says so, and uses its
built-in factory and test. To take the new scaffold, either:

- delete `model.rs.tera` and `migration.sql.tera` from `.rwfw/templates`, so the generator uses its own;
  or
- in `model.rs.tera`, write `#[sea_orm(table_name = "{{ table_name }}")]` without `schema_name`; in
  `migration.sql.tera`, drop the `CREATE SCHEMA` line and write `{{ table_name }}` where it has
  `{{ module }}.{{ table }}`; and copy `migration.sqlite.sql.tera`, `factory.rs.tera` and
  `test.rs.tera` from a new app (`rwfw new app tmp`) to edit them too.

An app on Postgres that wants to keep a schema per module keeps its templates as they are.

## 0.1.0-alpha.13 → 0.1.0-alpha.14

Nothing to do. 0.1.0-alpha.13 was not published to crates.io; from 0.1.0-alpha.12, follow the
section below. On Postgres, the test templates are now one per checkout of the app. The ones named the
old way (`<db>_tpl_*`) are dropped after a week without use.

## 0.1.0-alpha.12 → 0.1.0-alpha.13

Nothing breaks: `testing` is a new feature, off unless an app turns it on, and outside a test
`rwfw_core::clock::now()` is the system time. `rwfw docs testing` is the guide.

### Test the app in memory (optional)

1. In the `Cargo.toml` of the crate that exports `build_router` and `run_migrations` (`crates/app`),
   with the version and source the other RWFW crates use and the app's database feature:

   ```toml
   [dev-dependencies]
   rwfw-core = { version = "…", default-features = false, features = ["postgres", "testing"] }
   rwfw-macros = "…"
   serde_json = "1"
   ```

2. An app on Postgres writes `config/test.yaml` with the server the tests use. The harness creates and
   drops `<db>_tpl_*` and `<db>_t_*` there and never writes `<db>` itself; the user needs `CREATEDB`.
   An app on SQLite needs no file.

   ```yaml
   database:
     url: "postgres://rwfw:rwfw@localhost:54329/myapp_test"
   ```

3. The first test, in `crates/app/tests/health.rs`:

   ```rust
   use rwfw_core::testing::TestApp;

   #[rwfw_macros::test]
   async fn the_app_answers(app: TestApp) {
       app.get("/health").await.assert_ok();
   }
   ```

4. Tests that start a server, share a database, or reset tables between tests (testcontainers, a
   `serial` lock, unique emails from a counter) can move to `#[rwfw_macros::test]` one file at a time;
   both kinds run in the same `cargo test`.

### Read the time from the clock (recommended)

Replace `chrono::Utc::now()` with `rwfw_core::clock::now()` where a test needs to control the time
(expiry, schedules, `created_at`), so `app.travel(..)` moves it. A task spawned from a request takes the
clock along with `tokio::spawn(state.clock.clone().scope(work))`. To catch the calls left, in
`clippy.toml`:

```toml
disallowed-methods = [
  { path = "chrono::Utc::now", reason = "use rwfw_core::clock::now(), which tests can move" },
]
```

`NOW()` in SQL and `Instant` do not follow the test clock.

## 0.1.0-alpha.11 → 0.1.0-alpha.12

Nothing breaks: without `data-controller="precognition"` on a form, no precognitive request is sent. One
change of behavior: a request with `Precognition: true` to a route that reads `Form<T>` or `Json<T>` now
gets 415 instead of reaching the handler.

### Turn on live validation in an existing app (optional)

1. Copy `web/assets/precognition.js` from a new app (`rwfw new app tmp`) or from
   `crates/rwfw-app/web/assets/` in the rwfw repository to `crates/app/web/assets/`, and register it in
   `boot.js`:

   ```js
   import PrecognitionController from "/assets/precognition.js"
   window.Stimulus.register("precognition", PrecognitionController)
   ```

2. Update the app's copy of `web/templates/components/field/index.html.j2` from the same place. The error
   element is now always rendered, hidden when empty, and marked `data-precognition-error-for`; the input
   gets `aria-describedby`, `aria-invalid` and `data-invalid-class` / `data-valid-class`. A form written
   without `<x-field>` marks its own error elements (see "Live validation" in `rwfw docs frontend`).
3. On a form whose handler takes an `#[input]`, add `data-controller="precognition"`:

   ```jinja
   <form method="post" action="{{ route('/notes') }}" data-controller="precognition">
   ```

   Never on a form whose handler takes `Form<T>` or no input: move it to `#[input]` first (section
   "Move a form to `#[input]`" below). Such a route answers 415, and the log names it.

### Move a database rule to `check` (recommended)

A rule the use case checks against the database ("email already taken", "slug in use") can move to the
input, so live validation shows it too:

```rust
#[rwfw_macros::input(authorize = anyone, check = email_is_free)]
#[derive(Debug, serde::Deserialize, validator::Validate)]
pub struct SignupInput { /* .. */ }

async fn email_is_free(input: &SignupInput, auth: &mut Authorize<'_>) -> Result<(), AppError> {
    if !auth.validates("email") || input.email.is_empty() {
        return Ok(());
    }
    // query with auth.state().db; Err(AppError::Validation(..)) when taken
    Ok(())
}
```

Keep the check in the use case too when two requests can race (a unique index decides). See "Rules that
need the app: `check`" in `rwfw docs frontend`.

## 0.1.0-alpha.10 → 0.1.0-alpha.11

### Run `rwfw migrate` (required)

The flash, and the errors and input of a form that failed, now live in the `rwfw_flash` table, which a
migration of the core creates. Run `rwfw migrate` (or the app's own migrate command) after the upgrade.
Until then the boot logs "The rwfw_flash table is missing", the messages of `with_success`, `with_error` and
`with_info` are lost, and a form with errors answers 422 JSON.

### `AppError::Validation` from an HTML form now goes back to the page (check)

A handler that lets `AppError::Validation` out (with `?`) used to answer 422 with the JSON body, which the
user saw raw. For an HTML form it now answers `303` back to the page, which gets `errors` and `old`. A
handler that catches the error and renders the form again with `render_status` is unchanged.

- A script that posts a form body and reads the 422 JSON sends `Accept: application/json`.
- A GET handler that passes its own `old` or `errors` prop replaces the shared one; rename it, or drop it
  once the form uses the shared one.

`grep -rn "AppError::Validation\|\"old\"\|\"errors\"" crates/` finds them.

### The app's own login or sign-up template (if it has one)

Add `data-turbo="false"` to the `<form>` of an `auth/login` or `auth/register` template the app overrides.
Those pages reload on a Turbo visit, so with Turbo the errors of a failed sign-in would be read by Turbo's
fetch and the reloaded page would show none.

### Move a form to `#[input]` (recommended, one form at a time)

Nothing breaks if you wait: `Form<T>` keeps working, and gets `old` back too. To move a form:

1. In the module's `Cargo.toml`: `validator = { version = "0.20", features = ["derive"] }`, if missing.
2. On the input struct:

   ```rust
   #[rwfw_macros::input(authorize = can("blog.posts.create"))]
   #[derive(Debug, serde::Deserialize, validator::Validate)]
   pub struct CreatePostInput {
       #[validate(length(min = 1, max = 200, message = "Title is required"))]
       pub title: String,
   }
   ```

   Pick the rule: `anyone`, `authenticated`, `can("..")`, or a fn of the app (see "Who may send it" in
   `rwfw docs frontend`). An `Option<T>` field now gets `None` for an empty value; one that must be filled
   adds `required(..)`.
3. In the POST or PUT handler: take `input: CreatePostInput` (last, with no `Form(..)`), return
   `Result<Response, AppError>`, use `?` on the use case, and drop the permission check and the `match` that
   renders the form again with 422. A handler that kept `Form<CreatePostInput>` would skip `authorize` and
   the rules.
4. In the GET handler, stop passing `old` and `errors`. In the template, fill each field with
   `old.<field> | default(<the record's value>)` and show `errors.<field>`.
5. A field that must never come back to the page (a document number) goes in the config:

   ```yaml
   forms:
     secret_fields: [cpf, cnpj]
   ```

See "Forms & validation" in `rwfw docs frontend`.

### Scaffold templates in `.rwfw/templates` (optional)

The app's copies keep generating the old pattern, which still works. To generate `#[input]` inputs, take
these five files from a new app (`rwfw new app scratch`) together: `use_case_create.rs.tera`,
`use_case_update.rs.tera`, `route_index.rs.tera`, `route_item.rs.tera` and `form.html.j2.tera`. The new
use cases with the old routes would compile but skip the rules: the old routes read the input with
`Form<T>`, and the new use cases leave the rules to `#[input]`.

## 0.1.0-alpha.9 → 0.1.0-alpha.10

### Turbo Frame requests can get a fragment (no action needed)

Nothing breaks. A template block named like a `<turbo-frame>` id, holding that frame, is now sent alone to
a request from the frame, instead of the full page. Turbo handles both answers the same way. Before you
upgrade, `grep -rn "<turbo-frame" crates/` shows the frames an app has; a frame whose block is inside an
`if` or a `for` keeps getting the full page. See "Turbo Frames and fragments" in `rwfw docs frontend`.

### Navigation policy: logout and SSO without Turbo, morph, prefetch guard (recommended)

Nothing breaks. On its own, `mod-auth` now ignores a prefetch of the SSO start and marks the logout
response `no-store`, and a form posted without Turbo passes the CSRF check with its `_csrf` field. The rest
lives in the app's layouts, which `rwfw new` copied into the app; apply it by hand.
`grep -rn 'auth/logout\|loginUrl' crates/` finds the forms and links.

1. **Logout form** (`layouts/app.html.j2` and any other): add `data-turbo="false"`. With SSO this is what
   lets the logout reach the identity provider; Turbo's `fetch` cannot follow that redirect, so today the
   screen stays signed in and the provider keeps its session.

   ```html
   <form method="post" action="/auth/logout" data-turbo="false">
   ```

2. **A login template of the app's own with SSO buttons**: add `data-turbo="false"` to each
   `<a href="{{ p.loginUrl }}">`, for the same reason.

3. **`layouts/base.html.j2`**, inside `<head>` after `<title>`:

   ```jinja
   <meta name="turbo-refresh-method" content="{% block turbo_refresh_method %}morph{% endblock %}">
   <meta name="turbo-refresh-scroll" content="{% block turbo_refresh_scroll %}preserve{% endblock %}">
   <meta name="turbo-prefetch" content="{% block turbo_prefetch %}true{% endblock %}">
   {% if sensitive %}<meta name="turbo-cache-control" content="no-cache">{% endif %}
   {% block head %}{% endblock %}
   ```

   The first two lines change how a form that redirects back to the same page renders: Turbo morphs the
   page and keeps the scroll. Try the app's forms after adding them; a page that misbehaves overrides
   `{% block turbo_refresh_method %}replace{% endblock %}`, and a widget that must stay untouched gets an
   `id` and `data-turbo-permanent`.

4. **`layouts/auth.html.j2`**, after the `extends` line (it needs the `head` block of step 3):

   ```jinja
   {% block head %}<meta name="turbo-visit-control" content="reload">{% endblock %}
   ```

Then look for GET routes that are expensive or change something and put `rwfw_core::view::no_prefetch` on
them, and `rwfw_core::view::sensitive` on routes with personal data. See "Navigation policy" in
`rwfw docs frontend`.

### Page metadata: title with the app's name, description, Open Graph (recommended)

Nothing breaks. The `striptags` and `truncate` filters and the `app_url` prop are there after the upgrade;
the head tags live in the app's `layouts/base.html.j2`, which `rwfw new` copied into the app. Apply them by
hand:

1. **`layouts/base.html.j2`**: replace the `<title>…</title>` line with the block below. If the app
   added a `{% block meta %}` or similar for its description, remove it: its pages move to
   `{% block description %}` (step 3).

   ```jinja
   {%- with %}
   {%- set head_title %}{% block title %}{% endblock %}{% endset %}
   {%- set head_description %}{% block description %}{% endblock %}{% endset %}
   {%- set head_image %}{% block image %}{% endblock %}{% endset %}
   {%- set head_og_type %}{% block og_type %}website{% endblock %}{% endset %}
   {%- set head_canonical %}{% block canonical %}{% endblock %}{% endset %}
   {%- set head_robots %}{% block robots %}{% endblock %}{% endset %}
   {%- set site_name = app_title | default("RWFW") %}
   {%- set page_title = head_title | striptags %}
   {%- set description = head_description | striptags %}
   {%- set image = head_image | striptags %}
   {%- set canonical = head_canonical | striptags %}
   {%- set robots = head_robots | striptags %}
   {%- macro absolute(url) %}{% if app_url and url is startingwith("/") and url is not startingwith("//") %}{{ app_url }}{% endif %}{{ url }}{% endmacro %}
   <title>{% if page_title %}{{ page_title }} · {% endif %}{{ site_name }}</title>
   {%- if description %}
   <meta name="description" content="{{ description }}">
   {%- endif %}
   {%- if robots %}
   <meta name="robots" content="{{ robots }}">
   {%- endif %}
   {%- if canonical %}
   <link rel="canonical" href="{{ absolute(canonical) }}">
   {%- endif %}
   <meta property="og:site_name" content="{{ site_name }}">
   <meta property="og:title" content="{{ page_title or site_name }}">
   <meta property="og:type" content="{{ head_og_type | striptags }}">
   {%- if description %}
   <meta property="og:description" content="{{ description }}">
   {%- endif %}
   {%- if canonical %}
   <meta property="og:url" content="{{ absolute(canonical) }}">
   {%- endif %}
   {%- if image %}
   <meta property="og:image" content="{{ absolute(image) }}">
   {%- endif %}
   <meta name="twitter:card" content="{{ "summary_large_image" if image else "summary" }}">
   {%- endwith %}
   ```

2. **Titles that already carry the app's name.** The layout now adds it, so a title written as
   `Members · Acme` would come out as `Members · Acme · Acme`. Find them with
   `grep -rn "block title" crates/` and keep only the page's part. A page whose title block printed the
   app's name alone (the home page, often) can drop the block.

3. **Public pages** (posts, documentation, landing, signup): fill `description`, and `image` where there is
   one, as in "Page metadata" of `rwfw docs frontend`.

4. **Config**: set `app.url` to the public URL in production (`app.url` in `config/production.yaml`, or
   `RWFW__APP__URL`), and `http://localhost:3000` in development. Without it `og:image` and `og:url` stay
   relative and link previews show no image. Check also that `config/production.yaml` has `app.title`:
   apps generated before this release lacked it and were called "RWFW" in production.

In the app's other layouts, `app_title | default(value="RWFW")` prints `{"value": "RWFW"}` when
`app_title` is missing; write `default("RWFW")`.

### PUT, PATCH and DELETE from forms (no action needed)

Nothing breaks: routes in POST keep working. After the upgrade, a form-encoded POST with a `_method` field
of `put`, `patch` or `delete` reaches the handler for that method; `grep -rn 'name="_method"' crates/`
finds the forms that already send such a field. Two things to know:

1. **The router from `build()` has a fallback**: the app itself, so that `_method` acts before routing. Do
   not call `.fallback(..)` on it, which would replace the whole app; give a 404 handler to
   `RwfwApp::fallback(handler)`. Merging a router that has its own fallback into it panics at
   boot. Routes, merges and layers added after `build()` work as before.
2. **The scaffold templates in `.rwfw/templates`** are copies from when the app was created, and
   `rwfw generate` prefers them. To generate update and delete with `_method`, delete the six that changed,
   if the app never edited them, and the generator uses the built-in ones:

   ```bash
   cd .rwfw/templates && rm route_edit.rs.tera route_item.rs.tera form.html.j2.tera \
     page_index.html.j2.tera page_edit.html.j2.tera page_show.html.j2.tera
   ```

   An app that edited them finds the new ones in a scratch app (`rwfw new app scratch`) and carries its
   changes over.

To move an update or delete of your own to the real method: give the route `.put(..)`, `.patch(..)` or
`.delete(..)`, point the form at the resource URL with `method="post"`, and add
`<input type="hidden" name="_method" value="put">`. See "PUT, PATCH and DELETE from a form" in
`rwfw docs frontend`.

### Links checked at boot: `route()` and `route!` (no action needed)

Nothing breaks: the check only covers links written with `route()` or `route!`, and URLs written by hand
keep working. After the upgrade:

- A template can write `{{ route('/blog/posts/{id}', id=post.id) }}`, and Rust code can write
  `route!("/blog/posts/{id}", id = post.id)` (`rwfw_macros::route`). The path is the route's full pattern,
  as the app mounts it.
- `RwfwApp::build()` fails when one of them names no route, and lists every such link. A variable or
  macro named `route` in a template hides the function there, and the check would read the calls to the
  macro; none of the known apps has one.
- Every file route is in the table. A route written by hand in `Module::routes()` joins it with
  `.route(declare("/x"), ..)` (`rwfw_core::routes::declare`). A route the app adds after `build()` joins it
  with `RwfwApp::declare_route("/x")` before `build()`.

To adopt it, change one link at a time. `grep -rn 'href="/\|action="/' crates/` finds the template links,
and `grep -rn 'Redirect::to(' crates/` the redirects. Values that may hold `&`, `?` or `#`, such as a
`return_to`, are the ones to move first.

**The scaffold templates in `.rwfw/templates`** changed again: seven of them, eight counting the six of
"PUT, PATCH and DELETE from forms". If the app never edited them, delete all eight so `rwfw generate` uses
the built-in ones:

```bash
cd .rwfw/templates && rm route_index.rs.tera route_edit.rs.tera route_item.rs.tera form.html.j2.tera \
  page_index.html.j2.tera page_create.html.j2.tera page_edit.html.j2.tera page_show.html.j2.tera
```

See "Links and redirects" in `rwfw docs frontend`.

### Slow parts and polling: `<x-lazy>` and `<x-poll>` (optional)

Nothing breaks. Two things change for every app:

- **`turbo_frame` in templates.** It holds the request's `Turbo-Frame` header when there is one, and
  replaces a prop of that name on those requests. None of the known apps has one.
- **Fuller template errors.** An error inside a component now shows its cause in the log and on the
  template error page.

The components and their controllers live in the app, which `rwfw new` set up. To use them in an
existing app, take these four files from the `crates/rwfw-app/web/` folder of the RWFW tag you upgrade to:

- `templates/components/lazy/index.html.j2`
- `templates/components/poll/index.html.j2`
- `assets/lazy.js`
- `assets/poll.js`

Put them under the app's `web/`, then register the controllers in `web/assets/boot.js`:

```js
import LazyController from "/assets/lazy.js"
import PollController from "/assets/poll.js"
window.Stimulus.register("lazy", LazyController)
window.Stimulus.register("poll", PollController)
```

The two `import` lines go with the other imports, and the two `register` lines after
`Application.start()`. `<x-poll>` needs the `duration_ms` filter, which comes with the upgrade.

`grep -rn 'setInterval\|loading="lazy"' crates/` finds polling and lazy frames written by hand. See "Slow
parts and polling" in `rwfw docs frontend`.

### Asset cache: `asset()` and `ETag` (recommended)

Nothing breaks, and one thing improves with no change to the app: `/assets/*` and `/vendor/*` now answer
with an `ETag` and `Cache-Control: no-cache`, so the browser asks again and gets a `304` instead of
downloading each file on every full page load. In production they used to come with neither.

To have the browser keep the CSS and `boot.js` for a year without asking, link them with `asset()` in the
base layout and mark them `data-turbo-track="reload"`:

```jinja
<link rel="stylesheet" href="{{ asset('app.css') }}" data-turbo-track="reload">
<script type="module" src="{{ asset('boot.js') }}" data-turbo-track="reload"></script>
{% if is_development %}<script src="{{ asset('dev-livereload.js') }}" defer data-turbo-track="reload"></script>{% endif %}
```

- `asset('app.css')` gives `/assets/app.css?v=<hash of the file>`, cached as immutable. With
  `data-turbo-track`, a tab opened before a deploy loads the whole page on its next Turbo visit instead of
  showing the new HTML with the old CSS and JS.
- Put `data-turbo-track` only in the layout every page shares: a tracked tag that some pages have and
  others do not turns every visit between them into a full page load.
- Leave the `import` lines of `boot.js` as they are. Without the import map (below), a module imported by
  path keeps its plain URL, revalidated by its `ETag`; with it, the map gives that URL its version.
- Once a template uses `asset('…')` with a literal path, `RwfwApp::build()` fails when the file is not in
  `web/assets` (or in the overlay or the embed), with the file, the line and a suggestion. A file the
  build generates, such as a Tailwind output that is not committed, has to exist before the app starts.
- A variable or macro named `asset` in a template hides the function there, and the check would read the
  calls to the macro. None of the known apps has one.

`grep -rn '"/assets/' crates/*/web/templates` finds the paths written by hand. See "Assets & the shell" in
`rwfw docs frontend`.

### Third-party JavaScript: `rwfw vendor` (optional)

Nothing breaks: the `vendor.lock` an app has is read as it is. Three things it can use:

- **Check the lock in CI.** `rwfw vendor verify`, run in the app's folder, needs no network and fails when
  a vendored file, the lock and the `integrity` in the layout disagree. Before, an old `integrity` in the
  layout only showed up in the browser console.
- **Upgrade Turbo and Stimulus in one command.** `rwfw vendor add @hotwired/turbo@<version>` and
  `rwfw vendor add @hotwired/stimulus@<version>` write over `web/vendor/turbo.min.js` and
  `web/vendor/stimulus.min.js`, update the lock and replace the `integrity` in the layout. Read the
  library's release notes before moving a major version.
- **Add a library.** `rwfw vendor add chart.js` brings it and its dependencies into `web/vendor`; import
  the name or the path it prints. See "Third-party JavaScript" in `rwfw docs frontend`.

The first `add` or `remove` rewrites `vendor.lock`: it gets the new header, keeps every entry and field,
and drops any other comment. A script that reads the lock keeps working, since it is still TOML with the
same four fields; only entries `add` creates have the new optional fields `requires` and `dependency`.
A folder of the app's own files under `web/vendor` stays as it is, and `verify` lists it as a note.

`add` keeps one copy of each module: when a vendored file imports another, the import points at the newest
copy that the importer's `package.json` accepts, and an upgrade outside that range keeps the old copy for
the importer. A Stimulus component brought with `add` imports the app's `vendor/stimulus.min.js`.

### Import map: `importmap()` (recommended)

Nothing breaks: an app whose templates do not call `importmap()` keeps its layout and its fixed CSP
header. Both kinds of layout the known apps have can take it.

**A layout from alpha.7 on (no inline script).** Replace the two `modulepreload` links with one call,
before `{% block head %}`:

```jinja
{{ importmap(preload=["@hotwired/turbo", "@hotwired/stimulus"]) }}
{% block head %}{% endblock %}
```

Remove the old links: their URL has no version, so they would download Turbo and Stimulus a second time.
`boot.js` and the controllers keep their imports by path, and the map gives each path its version: Turbo,
Stimulus and the controllers come from the browser's cache on the next full page load, instead of a `304`
each. Under the strict CSP the server adds the map's hash to `script-src` by itself. A library that
`rwfw vendor add` brought can now be imported by its name.

**An import map written by hand** (the layouts from before alpha.7, with `'unsafe-inline'` in the CSP):
replace the `<script type="importmap">…</script>` with `{{ importmap() }}`, in the same place, before any
module. The names `@hotwired/turbo` and `@hotwired/stimulus` stay, now with the version and the
integrity. A name that is not a vendored package, such as `rwfw-reactive`, is not in the generated map:
import that file by its path, `/assets/reactive.js`. A CSP with `'unsafe-inline'` stays as it is, and the
map runs without a hash.

Moving to the strict CSP (`rwfw_core::config::STRICT_CONTENT_SECURITY_POLICY`) still means moving the
other inline scripts to files: the `<script type="module">` that starts Stimulus becomes
`web/assets/boot.js`, loaded with `<script type="module" src="{{ asset('boot.js') }}">`, and the same for
any other inline script, such as a theme switcher. The import map is no longer one of them.

**A handler that sets its own `Content-Security-Policy`** on a page with the map adds its hash:

```rust
let csp = state.assets.import_map().add_to_csp(MY_CSP);
```

Once a template calls `importmap()`, `RwfwApp::build()` fails when `vendor.lock` does not read or names a
JS file that `web/vendor` does not have; `rwfw vendor verify` says which. A binary that embeds its `web/`
files, as `rwfw-app` does, gives its `AssetEmbed` the lock and the list of assets, so it builds the same
map without `web/`:

```rust
AssetEmbed::new(vendor, asset)
    .with_vendor_lock(include_str!("../web/vendor.lock"))
    .with_asset_list(|| Assets::iter().collect())
```

`grep -rn 'type="importmap"\|modulepreload' crates/*/web/templates` finds what to replace. See "The import
map" in `rwfw docs frontend`.

## 0.1.0-alpha.8 → 0.1.0-alpha.9

### `rwfw_core::inertia` is gone (breaking)

The shim announced in alpha.8 is removed: `Inertia`, `rwfw_core::inertia::shared::*` and the `Inertia`
re-export in the prelude no longer exist. If the app still compiles on alpha.8 without deprecation warnings
and has no `inertia` left in its code (`grep -rn inertia crates/`), there is nothing to do. Otherwise apply
the table in the alpha.7 → alpha.8 section below.

### Agent instructions and the guides of your RWFW version (optional)

Nothing breaks. Install the new CLI and, in the app root, run:

```bash
rwfw agents sync
```

It writes the RWFW block to `AGENTS.md` and `CLAUDE.md` (creating them when missing, appending to them
otherwise) and the `rwfw-*` skills to `.agents/skills/` and `.claude/skills/`. Text outside the
`<!-- rwfw:start -->` / `<!-- rwfw:end -->` markers, the `dev-workflow` block and other skills stay as they
are. Review the diff and commit it; run it again after each upgrade.

`rwfw docs` serves the guides from the `rwfw-core` in `Cargo.lock`. An app still on `0.1.0-alpha.8` from a
Git tag or a local path gets the guides from that checkout; from crates.io, `rwfw docs` points at the tag
on GitHub until the app moves to 0.1.0-alpha.9, the first release that carries the guides.

## 0.1.0-alpha.7 → 0.1.0-alpha.8

### The `inertia` module is now `view::shared` + `RedirectExt`

The React/Inertia renderer left RWFW a while ago; what stayed under `rwfw_core::inertia` was the shared props
and the flash redirects. They moved to their real home. **`rwfw_core::inertia` still compiles in alpha.8 as a
shim and is removed in alpha.9.** Only the `Inertia` struct emits a deprecation warning: Rust does not warn on
deprecated re-exports, so `InertiaSharedProps` keeps compiling silently until alpha.9. Search for it.

| Before | After |
|---|---|
| `rwfw_core::inertia::shared::InertiaSharedProps` | `rwfw_core::view::shared::SharedProps` |
| `rwfw_core::inertia::shared::inertia_shared_middleware` | `rwfw_core::view::shared::shared_props_middleware` |
| `rwfw_core::inertia::{SharedData, shared::FlashData, ...}` | `rwfw_core::view::shared::{SharedData, FlashData, ...}` |
| `Inertia::redirect(url)` | `Redirect::to(url).into_response()` |
| `Inertia::redirect_with_success(url, msg)` | `Redirect::to(url).with_success(msg)` |
| `Inertia::redirect_with_error(url, msg)` | `Redirect::to(url).with_error(msg)` |
| `Inertia::redirect_with_info(url, msg)` | `Redirect::to(url).with_info(msg)` |
| `inertia.redirect_back_with_errors(errors)` | no direct replacement yet; a session-based redirect back arrives with `#[rwfw::input]` (roadmap R12). Re-render the form with `v.render_status(422, ..)` meanwhile. |

`SharedProps` is the same type the shim exports as `InertiaSharedProps`, so a middleware that reads or
edits the extension keeps working during the transition, whichever name it uses.

`Redirect` is axum's (`axum::response::Redirect`), and `RedirectExt` lives in `rwfw_core::view`. Both are in
`rwfw_core::prelude`.

Mechanical part, from the app root (review the diff afterwards):

```bash
# shared props
grep -rl --include=*.rs 'InertiaSharedProps\|inertia_shared_middleware\|rwfw_core::inertia::' crates \
  | xargs -r sed -i -E \
    -e 's/rwfw_core::inertia::shared::InertiaSharedProps/rwfw_core::view::shared::SharedProps/g' \
    -e 's/\bInertiaSharedProps\b/SharedProps/g' \
    -e 's/rwfw_core::inertia::shared::inertia_shared_middleware/rwfw_core::view::shared::shared_props_middleware/g' \
    -e 's/rwfw_core::inertia::shared::/rwfw_core::view::shared::/g'

# single-line redirect calls whose first argument has no comma
grep -rl --include=*.rs 'Inertia::redirect' crates \
  | xargs -r sed -i -E \
    -e 's/Inertia::redirect_with_(success|error|info)\(([^,]+), /Redirect::to(\2).with_\1(/g' \
    -e 's/Inertia::redirect\(([^()]*)\)/Redirect::to(\1).into_response()/g' \
    -e 's/use rwfw_core::inertia::Inertia;/use rwfw_core::view::RedirectExt;/'
```

Then by hand:

- calls the regex skipped (multi-line, or a first argument such as `&format!("/x/{}", id)`):
  `grep -rn 'Inertia::' crates`;
- make sure each touched file imports `axum::response::Redirect` (and `IntoResponse` where
  `.into_response()` appeared), or uses `rwfw_core::prelude::*`;
- `cargo check`.

### Session tokens are stored hashed (security)

`auth_sessions.token` now holds the SHA-256 of the session cookie (lowercase hex), never the cookie
itself. Before, anyone who could read the table (a dump, a leaked backup, a read-only SQL injection)
could copy a token into a cookie and sign in as someone else. The functions in `rwfw_core::auth` keep
their signatures and hash internally. See [docs/AUTH.md](docs/AUTH.md).

The `auth` module brings migration `202612050001_hash_session_tokens`:

- **Postgres:** hashes in place the rows written by alpha.7 or earlier, so nobody is signed out. Rows
  in another shape (an app that already stored a hash) stay as they are.
- **SQLite:** has no SHA-256 function, so the migration deletes every session and people sign in again
  once.

Replace every instance at once. An old instance does not find the converted sessions, and a session it
creates after the migration is stored in clear text, which the new code never matches. Either way the
person only has to sign in again.

**If your app writes `auth_sessions` rows itself**, this is a breaking change: store
`rwfw_core::auth::session_token_hash(&token)` in `token`, or the new code never finds those sessions
and nobody can sign in. Find those writes with:

```bash
grep -rn --include=*.rs 'INSERT INTO auth_sessions\|UPDATE auth_sessions' crates
```

An app with its own copy of the `auth` module (rather than the `mod-auth` crate) does not get the
migration either: copy both `202612050001_hash_session_tokens*.sql` files into it and list them in its
`migrations/mod.rs`.

### Sign-in routes can be turned off

Three new keys under `auth:`, all `true` by default, so nothing changes unless you set them:

```yaml
auth:
  password_login: true   # POST /auth/login
  registration: true     # POST /auth/register
  sso: true              # /auth/sso/*
```

A route that is off answers 404. The GET pages keep rendering, and the default templates hide what is
off. An app that blocked these routes with its own middleware can drop that middleware and set the keys.

One behavior change: an `auth:` section that does not parse used to fall back to the defaults silently.
It now logs `Invalid auth config` and turns the three routes off until the section is fixed. After
upgrading, sign in once and check the log.

### RWFW is on crates.io (optional switch)

Git tags keep working, so nothing has to change. To move to crates.io, replace
`git = "https://github.com/brunosps/rwfw", tag = "v0.1.0-alpha.8"` with `version = "=0.1.0-alpha.8"`
on every RWFW crate, in every `Cargo.toml` of the app, in one change; keep `default-features` and
`features` as they are. Mixing a Git and a crates.io copy compiles RWFW twice, and the two copies do not
share types or module registrations. Details in
[docs/DISTRIBUTION.md](docs/DISTRIBUTION.md#moving-an-app-from-git-to-cratesio).

`rwfw_tauri::serve_in_background` is gone, because it booted the dogfood app. Call
`rwfw_tauri::serve_in_background_with(config, my_app::build_router)`. Generated desktop shells use
`desktop::attach` and need no change.
