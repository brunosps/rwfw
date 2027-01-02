# Changelog

What changed in each RWFW release. Upgrade steps live in [UPGRADING.md](UPGRADING.md); the plan for upcoming
releases is in [docs/ROADMAP.md](docs/ROADMAP.md). Releases up to 0.1.0-alpha.7 are described only by their
git history (`git log v0.1.0-alpha.6..v0.1.0-alpha.7`, and so on).

## 0.1.0-alpha.42 (2027-01-02)

### Changed

- In the tests of an app on Postgres, `app.db()` and the pool of the requests wait up to 5 min for a connection, and not
  8 s, and the harness connects again when the process was stopped meanwhile: a machine that freezes its tests to cool
  down no longer fails them for the connection that was opening. On SQLite the wait is still 8 s.

### Fixed

- RWFW told some errors of Postgres by their text in English, so on a server with `lc_messages` in another language, as
  one installed on a system in Portuguese, it did not know them. It now goes by the code of the error:
  - a table or a column that is not there yet, before `migrate`: the features stopped the app instead of starting with
    the values of the code, and the queue, the scheduler, the bell, the presence, the storage, the cache and the limits
    took it for a failure of the database, without saying to run `migrate`;
  - a deadlock between two writes of a budget, which was not tried again;
  - a write that row-level security refuses, which was a 500 and not a 404. It was refused all the same;
  - a missing right of the app's role, a full queue of notifications, and a login that cannot act as the role of
    `Scope::unscoped`: the log did not say what to do.
- [docs/JOBS.md](docs/JOBS.md#what-a-step-guarantees) promised one attempt more when the answer to the record of a step
  is lost. With `attempts = 1` there is none: the first failure ends the job. Only the text changed.

## 0.1.0-alpha.41 (2026-12-31)

### Added

- A job in steps ([docs/JOBS.md](docs/JOBS.md#steps)): `ctx.step(name, work)` records what each step gave, and an attempt
  after a crash or a failure goes on from the first one that is not recorded. `ctx.sleep_until(name, at)` waits until a
  date without a slot or an attempt. (R29)
- The recorded steps, without their values, in `rwfw jobs show`, in the page of a job in the panel, in
  `JobDetails::steps()` and, for tests, in `app.jobs().steps(id)`. (R29)
- A migration of RWFW, `202612310001`: the column `steps` of `rwfw_jobs`. (R29)

### Changed

- The worker does not start without the column `steps` of `rwfw_jobs`. (R29)

### Fixed

- `auth.guests` without `RWFW_SECRET_KEY` was refused only when the app said its environment, and a server without
  `RWFW_ENV` counts as development. The links of the app's own mails were then made from two numbers that are in the log.
  The boot now asks for the key unless development or test is declared, as the second factor already did.

## 0.1.0-alpha.40 (2026-12-29)

### Added

- Each organization of an app signs its people in by its own provider: Google Workspace, Microsoft Entra, Okta,
  Keycloak ([docs/SSO.md](docs/SSO.md#the-sign-in-of-each-organization)). `auth.org_sso` (off by default), the page
  `/auth/sso`, and `mod_auth::org_sso`: `connect`, `find`, `disconnect`, `confirm_domain`, `remove_domain` and
  `OnSignIn`. (R36)
- `rwfw auth org-sso list`, `confirm-domain` and `remove-domain`: whoever runs the app says which email domains are
  whose. (R36)
- A migration of mod-auth, `202612290001`: `auth_org_connections` and `auth_org_domains`. (R36)
- `entry::Method::OrgSso`, the limits `auth.org_sso.ip` and `auth.org_sso.connect`, and `AppConfig::is_local_declared`. (R36)
- `notifications.timezone`: the zone of the hours in the bell. Without it, `schedule.timezone`, and then UTC.

### Fixed

- An answer a shared cache may keep (`Cache-Control: public` or `s-maxage`) went out with the cookie `rwfw_csrf` for
  whoever did not have one, and the cache would give the same code to everybody. It now goes without the cookie.
- The bell wrote its hours in UTC, whatever the zone of the app.
- `GET /auth/sso/{provider}/callback` wrote the `error` and the provider's name of the address to the log as they came:
  with `logging.format: pretty`, whoever opened it could add lines. They go without line breaks, and only the start.
- A form refused by the validation kept every field but the ones with `password` in the name, `client_secret` among them,
  in `rwfw_flash` for its next page. A field with the word `secret` in its name is no longer kept.

## 0.1.0-alpha.39 (2026-12-28)

### Added

- Counting the queries of a request ([docs/TRACING.md](docs/TRACING.md)): `assert_queries_at_most(n)`,
  `assert_no_repeated_queries()` and `queries()` on a `TestResponse`. In development, the log warns when a
  statement runs 5 times or more in a request, and each answer has a `Server-Timing` header. (R32)
- A number for each request, in every line of its log (`request{trace=…}`) and in the jobs it enqueues
  (`job{trace=…}`); `rwfw_core::trace::current()` gives it to the app. (R32)
- `trace.endpoint` sends the requests, their queries and their jobs to a tool that speaks OpenTelemetry, without
  the values, the paths, the errors, the user or the address. Off by default. (R32)
- Features an app turns on and off by command, without a new version ([docs/FEATURES.md](docs/FEATURES.md)):
  `rwfw_core::feature!`, `state.features.on(..)`, `feature("…")` in the templates, `rwfw features list`, `on`,
  `off` and `reset`, and `TestApp::set_feature`. (R31)
- Two migrations of RWFW: `202612280001` (the column `trace` of `rwfw_jobs`) and `202612280002`
  (`rwfw_features`). (R31, R32)

### Changed

- The lines of the log of a request are inside `request{…}`. (R32)
- The worker does not start without the column `trace` of `rwfw_jobs`. (R32)
- On SQLite, the plain jobs of a batch and of `enqueue_many_in` go in one statement for each 1000, as on Postgres; before,
  one for each job. (R32)

### Fixed

- `UserRepository::update` of mod-auth kept `email_verified_at` when it changed the email, so an address nobody proved
  counted as confirmed. The mark now goes with the old email, and the account confirms the new one. The same email in
  another case keeps it.

## 0.1.0-alpha.38 (2026-12-27)

### Added

- Blocking an account ([docs/AUTH.md](docs/AUTH.md#blocking-an-account)): `mod_auth::accounts::block` and
  `unblock`, `rwfw auth block` and `rwfw auth unblock`. Whoever is blocked comes in by no door, an app's own
  included; the sessions, the links, the personal API tokens and the guest accesses of the account end, and its
  open pages stop. The page `/auth/blocked` says so to who proved the account. (R40)
- A migration of mod-auth, `202612270001`: `blocked_at`, `blocked_by` and `blocked_reason` in `auth_users`. (R40)
- `rwfw_core::auth::Owes::Blocked` and `BLOCKED_PATH`, `notifications::Skip::Blocked`, `LinkError::Blocked` and
  `GuestError::Blocked`. (R40)
- `/admin/queues`, the panel of the queues (`jobs.panel`, off by default; [docs/JOBS.md](docs/JOBS.md#the-panel)):
  what died and what fails, with the error and the button that retries a dead job, for who has the permissions
  `jobs.view` and `jobs.retry`. (R30)
- `Jobs::failures`, `Jobs::details` and `Jobs::retry`, for an app's own page. (R30)

### Changed

- `rwfw_core::auth::find_user_by_id` gives `None` for a blocked account, and `user_has_permission` gives
  `false`. (R40)
- The boot stops when `auth_users` does not have the columns of the block. (R40)
- `LoginUserUseCase::execute` and `LocalAuthStrategy` refuse a blocked account with a 403 `account_blocked`, and
  `streams::Socket` and `streams::Data` check the block of the account given with `.user(..)`. (R40)
- The error of a `sensitive` job whose args do not decode no longer quotes them. (R30)

### Fixed

- An attribute passed to a component by expression keeps its value. `:maxlength="10"` came out as `maxlength`,
  with no number, and `:disabled="false"` as `disabled="False"`, which disables. Now a number is written, and
  `false` and `none` leave the attribute out; `aria-*` and `data-*` get `"false"`, and `aria-*` gets `"true"`.
  Attributes written as text do not change.

## 0.1.0-alpha.37 (2026-12-27)

Two-step sign-in and the confirmation before a sensitive action (R39), and a fix in the scheduler. An app that
does not turn `auth.second_factor` on only runs `migrate`: see [UPGRADING.md](UPGRADING.md).

### Added

- Two-step sign-in (`auth.second_factor`, off by default; [docs/SECOND_FACTOR.md](docs/SECOND_FACTOR.md)): the
  code of an authenticator app after any way in, ten recovery codes, and `required_roles` for who has to have
  it. The pages `/auth/second-factor`, `/auth/second-factor/code` and `/auth/second-factor/setup`, and the mail
  `auth.second_factor`. (R39)
- `rwfw_core::auth::Confirmed`, for a handler that wants the person to have confirmed a moment ago that it is
  them, with `within` and `spend`; the page `/auth/confirm`, `auth.confirm_ttl`, `AppError::ConfirmationRequired`
  and `rwfw_core::auth::confirm_session`. It does not need two-step sign-in. (R39)
- `mod_auth::second_factor::reset` and `rwfw auth reset-second-factor`, for the support to let in a person who
  lost the phone and the codes. (R39)
- Two migrations of mod-auth, `202612260001` and `202612260002`: columns in `auth_sessions` and `auth_users`,
  and the tables `auth_second_factors`, `auth_recovery_codes` and `auth_second_factor_events`. (R39)
- `rwfw_core::auth::create_session_with` and `NewSession`, `CurrentUser::has_second_factor` and
  `CurrentUser::confirmed_within`, and `AppState::second_factor`. (R39)
- `rwfw_core::seal`, which encrypts a value of the database with a key made from `RWFW_SECRET_KEY`. (R39)
- `TestApp::second_factor`. `TestApp::sign_in` gives a session that passed the second step and was confirmed
  now. (R39)
- The rate limits `auth.second_factor.ip` and `auth.second_factor.day`. (R39)

### Changed

- A live page whose session has a new value, with the same person signed in, opens its stream again. (R39)
- The boot stops when `auth_sessions` or `auth_users` does not have the columns of the migration. (R39)

### Fixed

- On Postgres, a round of the scheduler that failed sometimes did not write `failed_at` and `last_error`.

## 0.1.0-alpha.36 (2026-12-26)

API tokens (R35), and a fix in live validation. An app that does not turn `api_tokens` on changes little: see
"Changed" and [UPGRADING.md](UPGRADING.md).

### Added

- API tokens (`api_tokens`, off by default; [docs/API_TOKENS.md](docs/API_TOKENS.md)):
  `rwfw_core::api_tokens`, with a token of one resource and one role, personal or of the resource, that a
  program sends as `Authorization: Bearer`. `Authz::tokens` and `Authz::my_tokens` create, list, rotate,
  revoke and keep them; `ApiToken::run` for the tools of an MCP server. (R35)
- `Router::tokens()` (`rwfw_core::api_tokens::Tokens`), the routes where a token counts. (R35)
- `Policy::token_passes` and `Policy::token_roles`, `Who::is`, `Who::token`, `Principal::token` and
  `Actor::token_id`. (R35)
- `RwfwApp::api_tokens` with `api_tokens::Kind`, and `api_tokens::of_resource` and `of_person`, for an app
  without `Policy`. (R35)
- The event `ApiTokensNeedReview` and `api_tokens::notify_review`, with `mod_auth::accounts::credentials_changed`,
  which publishes `auth.sessions_revoked` and tells of the tokens to review. (R35)
- A core migration, `202612260001`, with the table `rwfw_api_tokens`. (R35)
- `TestApp::token`, `my_token`, `token_on` and `my_token_on`, `TestRequest::bearer` and
  `authz::testing::assert_filter_matches_token`. (R35)
- `AppConfig::api_tokens` and `Authorize::token`. (R35)
- The rate limits `rwfw.api_tokens.calls` and `rwfw.api_tokens.issued`. (R35)
- `rwfw api-tokens list|revoke`, for support. (R35)
- `rwfw_core::auth::sign_in_redirect` is public, for a guard of the app's own.

### Changed

- `rwfw_core::authz::Principal` and `Actor` have the variant `Token`. Both are `#[non_exhaustive]`. (R35)
- `require_auth` of mod-auth answers with `rwfw_core::auth::sign_in_redirect`, so a program with a `Bearer`
  gets a 401 and not the login page in an app with API tokens. In every app, that redirect now counts as a
  refusal, as the framework's own: on a route with `.guests()` it goes to `/auth/guest`, and
  `verify_authorized` does not take it for a forgotten check. (R35)

### Fixed

- Typing in a field now removes the error that came from the server, also one that arrived after the form
  connected. It is in `precognition.js`, which each app copies.

## 0.1.0-alpha.35 (2026-12-25)

Guests (R34, part 2), and a fix in the budgets with `concurrency`. An app that does not turn `auth.guests`
on changes nothing. See [UPGRADING.md](UPGRADING.md).

### Added

- Guests (`auth.guests`, off by default; [docs/AUTH.md](docs/AUTH.md#guests)): `mod_auth::guests` gives a
  grant of a role on one resource to an email, or to an account limited to it, and mails a link that
  works once. `/auth/guest`, the mail `auth.guest_invite`, `auth.links.guest`, `auth.guest_link_ttl`,
  `auth.guest_session_ttl`, `auth.guest_links_per_email` and `auth.guest_links_per_inviter`. (R34)
- `Router::guests()` (`rwfw_core::authz::Guests`), the routes where a guest exists, and `Authz::actor`,
  with `Actor`, `Guest` and `Grant`. (R34)
- A core migration, `202612250001`, with the tables `rwfw_grants`, `rwfw_grant_links` and
  `rwfw_guest_sessions`. (R34)
- `TestApp::guest`, `TestApp::guest_as` and `authz::testing::assert_filter_matches_guest`. (R34)
- `Scope::guest_only`, for a scope resolver of the app that lets a guest in. (R34)
- `Authorize::grants`, `ScopeResolver::names_tenant`, `MailContext::is_preview` and `AppConfig::guests`.
  (R34)
- The rate limits `auth.guest.open`, `auth.guest.again.ip`, `auth.guest.again.hour` and
  `auth.guest.again.day`. (R34)

### Changed

- `rwfw_core::authz::Principal` has the variant `Guest`. It is `#[non_exhaustive]`. (R34)
- A password set from a reset link deletes the SSO identities whose provider did not confirm the email, also
  in an account whose email was already confirmed. Only an app with `require_verified_email: false` has them.
  (R34)

### Fixed

- The first callers of a budget with `concurrency` that come at once no longer get a false
  `Reason::Concurrency` while a slot is free. The same happened after its idle slots were swept.
- A stream's refresh of the page keeps an error of live validation and its field together. Before, the message
  went away and the field stayed marked as invalid until the person typed again, or an error of the server came
  back beside a field already fixed. It comes in `stream.js`, with the crate: an app copies nothing.

## 0.1.0-alpha.34 (2026-12-25)

Sign in by a link in an email, part 1 of R34 ([docs/AUTH.md](docs/AUTH.md)), and what alpha.33 left pending. See
[UPGRADING.md](UPGRADING.md).

### Added

- Sign in by a link mailed to the account (`auth.login_link`, off by default; `auth.login_link_ttl`, 900
  seconds): `/auth/link`, `/auth/link/{token}`, the mail `auth.login_link` and `auth.links.login`. The request
  answers the same with and without an account. An account that signs in only by SSO does not enter by it, and
  one with a password and no confirmed email types it or replaces it. (R34)
- An invite that signs in, in an app without `auth.password_login`: `auth.invites` now works with
  `login_link` alone, with `/auth/invite/{token}` and `auth.links.invite`. (R34)
- `mod_auth::links::send_invite_from`, which says who invites in the mail and in the page. (R34)
- `mod_auth::entry::enter` and `entry::Method`, the one way every sign-in of mod-auth creates its session, for
  an app's own ways in too; `rwfw_core::auth::create_session_by`. (R34)
- `CurrentUser::auth_method` and `CurrentUser::authenticated_at`: how and when the session started
  (mod-auth migration `202612250001`). (R34)
- `TestApp::sign_in_by_link(email)`: from the request to the session, through the mail. (R34)
- The rate limits `auth.link.ip`, `auth.link.email_ip`, `auth.link.to` and `auth.link.open`. (R34)

### Changed

- `mod_auth::tokens::Purpose`, `mod_auth::config::LinkKind` and `mod_auth::jobs::Request` have new variants and
  are `#[non_exhaustive]` (UPGRADING). (R34)
- The fourth invite of an account in 24 hours is refused with the new `LinkError::TooMany`, in apps with
  `password_login` too (UPGRADING). (R34)
- The page of a new password asks for `auth.password_login` itself, now that `invites` can be on without it.
  (R34)
- The boot stops when a column of the session is missing, naming the column and the migration (UPGRADING).
  (R34)
- `mod_auth::mail::Invite` has the fields `signs_in` and `from`, `mail::SsoOnly` has `link`, and
  `config::Links` has `login` and `invite`; `accounts::Proof` has `other_way_in`, `accounts::Identity` has
  `email` and `pages::Again` has `Login` (UPGRADING). (R34)
- `rwfw-core` no longer depends on `axum-extra` and `tower-sessions`, and `rwfw-shared` no longer depends on
  `chrono` and `serde_json`: none of them was used there.

### Fixed

- An SSO identity whose provider confirmed another address no longer counts as confirmed for an account that
  nobody confirmed: a reset, a confirmation or a sign-in link takes it out with the others. Only an app with
  `require_verified_email: false` could have one. (R34)
- A sign-in by password or by SSO under way while a link changes the password or takes the identity out makes
  no session: it is checked again with the account locked. (R34)
- An SSO callback counts the session of its browser as it is when the provider answers: one that a link or a reset
  ended meanwhile no longer links an unconfirmed identity to the account. An account that is changing its email is not
  linked by the address it leaves.
- When a provider confirms the email of an account, an unconfirmed identity that someone planted at that same
  provider goes too. Only an app with `require_verified_email: false` could have one.
- A link of the account (sign-in, reset, confirmation) asked while its email changes is not sent to the address it
  leaves.
- A build without the `postgres` feature no longer warns about dead code in the job queue.
- The 403 of `require_permission` and the 415 of an `#[input]` body are an error page for a browser, and their
  JSON has `code` (`forbidden`, `unsupported_media_type`).
- `require_permission` and `require_auth` of `rwfw_core::auth` can be used as axum middleware: their future was
  not `Send`.
- The JSON errors that mod-auth writes itself have `code`, with the same string as `error`.

## 0.1.0-alpha.33 (2026-12-25)

Authorization by resource (R33, [docs/AUTH.md](docs/AUTH.md)), and messages by locale and error pages (R38,
[docs/I18N.md](docs/I18N.md)). See [UPGRADING.md](UPGRADING.md).

### Added

- Authorization by resource (`rwfw_core::authz`, `rwfw docs auth`, "Authorization by resource"): roles and
  actions declared as enums, the matrix and the cuts in `Policy`, the memberships in the app's table (with
  groups, active and expiry columns, and one level of inheritance), on the root of a child type, or in the
  framework's `rwfw_memberships`. `Authz` checks (`find`, `require`, `can`, `access`), filters a list in SQL
  and grants.
- `#[input(authorize = can_on(..))]`, `rules::can_on` for channels, `listen.authz()`, `call.authz()`,
  `ctx.authz()` (a refusal is a permanent failure of the job), and `member::<R>()` for the tenant resolver.
- `.verify_authorized()` on a group of routes, and `authz.verify: enforce`.
- `TestApp::grant`, `authz::testing::matrix` and `assert_filter_matches`.
- `rwfw authz roles|grant|revoke`.
- The demo's `/demo/projects`.
- A catalog of messages by locale: YAML in `web/locales/<locale>.yaml`, nested keys, CLDR plural forms, looked up
  language by language (`pt-BR`, `pt`, `en`) and, inside a language, app, module, framework. `t()` in the
  templates, the `Locale` extractor and `Locale::t`, `t_with` and `t_n` in Rust, `i18n::key!` for the boot's check,
  `Module::locales` with `rwfw_macros::embed_locales!` and `RwfwApp::locale_embed`. (R38)
- `app.locale` chooses the app's language, and `RwfwApp::locale(LocaleResolver)` chooses by request and by user.
  `AppState::default_locale`, `AppState::locale_for` and `Locale::scope` for work outside a request. An HTML answer
  gets `Content-Language`. (R38)
- rwfw and mod-auth ship their texts in `en` and `pt-BR`: pages, mails and their subjects, flashes, validation and
  limit messages, the storage and upload messages, the bell. An app overrides one key at a time. (R38)
- A mail takes `Mailable::locale()`, then the locale of the request that enqueued it, then `app.locale`; a
  `.subject.txt.j2` may use `t()`, and the other parts read the final subject as `subject`. (R38)
- A notification speaks the language of `Recipient::locale(..)`, then of who sends it, then `app.locale`:
  `to_database`, `to_mail` and the app's channels run in it, and its mail takes it. (R38)
- HTML error pages for a browser, from the app's `errors/<status>.html.j2` or `errors/default.html.j2`, else rwfw's;
  `app.error_pages: false` turns them off. `AppError::public(status, code)` with `message` and `details` for an
  error of the app, and `AppError::code()`. (R38)
- A generated app and the code of `rwfw generate scaffold` come with `en` and `pt-BR` catalogs. (R38)
- `i18n::testing::assert_catalog_complete` and `i18n.strict` for the tests. (R38)

### Changed

- A browser gets an HTML page where it got JSON or plain text on an error (UPGRADING).
- The JSON of every `AppError` has a `code` next to `error`, and so has the 403 of an unconfirmed email
  (`email_not_confirmed`). The CSRF refusal of a request that wants JSON is JSON,
  with the code `csrf`, where it was `text/plain` (UPGRADING). (R38)
- A validation `message` of the form of a key (`a.b`) is looked up in the catalog (UPGRADING).
- `Envelope::subject` drops NUL (a line break already became a space).
- `Mailable::envelope` runs in the mail's language, at the enqueue and in the death hook too. (R38)

## 0.1.0-alpha.32 (2026-12-24)

### Added

- `database.statement_timeout_ms`: Postgres's `statement_timeout`, set when each connection opens, on `state.db`, the
  requests' transactions, the services' pool and the job's `ctx.db()`. A cancelled statement (SQLSTATE 57014)
  answers 503 and logs one `error!` line on `rwfw::db`. Migrations, the CLI and the queue's own pools keep no limit.
  Absent, no limit; `0` is refused (`docs/SQL.md`).

### Fixed

- `TestApp`: a request for an absolute URL (`app.get("http://a.example.com/x")`) sends that URL's host as `Host`,
  as a browser does, so it reaches the router of `RwfwApp::host`; before, it named `localhost` and reached the app.
  A path alone still names `localhost`, and `.header("host", ..)` and `without_host()` still win.
- The host routers read the authority of an absolute-form request target before `Host` (RFC 9112, 3.2.2).

## 0.1.0-alpha.31 (2026-12-24)

### Changed

- `App::router()` returns the `Router` as it serves (owned, with the routers of other hosts in front), instead of
  `&Router` (UPGRADING).

### Fixed

- `App::map_router` changes only the app's hosts. With `RwfwApp::host(..)` or `app_host(..)`, the host split was put
  in front at `build_app`, so a route or a layer added by `map_router` (the `/` redirect, a page of errors) also
  answered on the other hosts and wrapped the 421. The split now goes in front when the router leaves the `App`.
- A component's `:attr="expr"` reads the page, not the component's props: the expressions are evaluated before the
  props are bound. `<x-field name="name" :value="name" />` on a page whose `name` was "" rendered `value="name"`,
  because `value` saw the `name` prop bound just before it; a declared prop that nobody passed (with its default),
  `content`, `slots` and `__attrs` shadowed the page the same way. No error and no warning came of it.

## 0.1.0-alpha.30 (2026-12-23)

### Added

- `RwfwApp::host("*.example.com", router)` serves another host from the same process with a router of its own
  (`Router<AppState>`), without the app's layers: it gets the `AppState`, `ClientIp` and the shared graceful
  shutdown, and no session, CSRF, flash, security headers, `/health` or framework routes. A pattern is an exact host
  or `*.` and a domain (any depth, not the apex); the `Host` header decides and `X-Forwarded-Host` is not read. A
  bad or repeated pattern stops `build_app`. `TestRequest::without_host()` sends no `Host`, and
  `.header("host", ..)` now names the host of a test request. See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).
- Chains and batches of jobs ([docs/JOBS.md](docs/JOBS.md), "Chains" and "Batches"). `state.jobs.chain_in(&conn,
  Chain::new().then(a).then(b).catch(c))` runs from 1 to 100 steps one after the other: the next is enqueued in the
  transaction of the completion of the one before, so a retry never duplicates it, and a dead step stops the chain and
  sends the `catch` once. `state.jobs.batch_in(&conn, Batch::new("name").add_many(..).then(a).catch(b).finally(c))`
  runs jobs in parallel with a count in `rwfw_job_batches`: `then` when all completed, `catch` at the first death,
  `finally` at the end; `.add_chain(chain)` counts a chain as one member and `cancel_batch_in(&conn, id)` stops the
  rest. `ctx.chain()` and `ctx.batch_id()` are for the log. Inside a group only `unique = "active"` holds, and
  `.scope(..)`, `debounce`, `throttle` and `unique = "pending"` (on the first step or a member) are
  `QueueError::NotInGroup`. A chain that is too big is `QueueError::ChainTooLarge`, too many steps
  `QueueError::ChainSteps`, callbacks too big `QueueError::BatchTooLarge`, a bad batch name `QueueError::BatchName`,
  and a `delay` or `expire_after` of more than 100 years in a group `QueueError::TooFar`. A completion that cannot get
  the batch's lock goes back with its attempt given back. Sensitive steps keep their args out of every row once they are gone. The maintenance
  counts what only it can see (a waiting member cancelled by `jobs:cancel`), closes a batch whose members were
  deleted, and deletes finished batches after `jobs.batch_days` (7). The worker does not start without the
  migration. (R28)
- `rwfw jobs batches [--open] [--name n]`, `rwfw jobs batch <id>` and `rwfw jobs cancel --batch <id>`; `rwfw jobs
  show` has a `chain` and a `batch` line (names, never args), and `rwfw jobs retry` warns about a member the batch
  counted already. (R28)
- Test harness: `app.jobs().batch(id)` (`BatchInfo`), `assert_batch_finished(id)`, `assert_batch_open(id)`,
  `assert_chained::<A, B>()` and `Ran::cancelled()`; `names()` has the order of a chain. See
  [docs/TESTING.md](docs/TESTING.md). (R28)
- The dogfood's `/demo/batch`: a chain of three steps and a batch of 50 jobs with `then`, `catch` and `finally`,
  whose counters go live to the page. (R28)
- The flash survives the refresh of a live page. The page that shows it keeps it for 120 s under a key, which
  `<x-stream>` sends back in `X-Rwfw-Flash`, so the refresh that follows a boot, a deploy, a reconnection or a
  message right after a redirect shows the message and the errors again instead of morphing them away. (R37)
- Two core migrations: `202612230001_add_job_chains_and_batches` (R28) and `202612230002_add_shown_to_rwfw_flash`
  (R37).
- `RwfwApp::app_host(pattern)`: with at least one, a host that matches no `app_host` and no `host(..)` gets 421
  Misdirected Request. IP literals, `localhost` and requests with no host still go to the app.
- The router of `RwfwApp::host(..)` runs in the app's clock (the `TestApp`'s, with `travel`), next to `ClientIp`.
- `<x-name>` finds a component in a module's `components/` folder, on disk or compiled in with `templates()`; the
  app's own component of that name wins.
- A mail can take its subject from a template: `<base>.subject.txt.j2`, with the same language fallback and
  context as the body. It replaces the envelope's subject in the message, the ledger, the dev page and
  `app.mail().render(..)`. An app can now translate the subjects of mod-auth's mails with
  `auth/mail/<name>.subject.txt.j2`.
- The bell's colors are CSS variables `--rwfw-bell-*`, each with the light color as its fallback, so a page can give
  the panel a dark theme.

### Changed

- `enqueue_many_in` with more than 1000 jobs goes in several `INSERT`s of 1000, with one notice per queue, in
  one transaction (a savepoint inside one). Up to 1000 is still one statement on Postgres; on SQLite, where each
  job is a statement, more than one job now goes in a transaction, so a failure leaves none. (R28)
- `AppConfig::security()` returns `anyhow::Result<SecurityConfig>`. Callers add `?`. An app whose `security:` has
  a key of the wrong type now fails the boot where it used to run with the defaults (UPGRADING).

### Fixed

- `enqueue_many_in` of plain jobs checks the session's tenant on Postgres, as `enqueue_in` does: a job of another
  tenant made from a tenant's transaction is `QueueError::TenantMismatch` instead of going in (UPGRADING).
- CSRF: the exemption for SSO now applies only to `/auth/sso/`, not to any path with an `/sso/` segment. A form
  post to `/o/acme/p/sso/save` is checked, and `_method` works on it.
- A template error on a page shows its detail only in development; elsewhere the page is a plain 500 and the
  detail stays in the log.
- A `security:` section that does not read stops the boot with the error and the field, instead of falling back
  to the defaults and dropping the configured CSP and HSTS.
- The bell's panel fits the screen up to 30rem wide, instead of leaving through the left edge.
- The time of an unread item in the bell reaches the AA contrast (4.64:1 instead of 4.44:1).
- `GET /auth/email/change` sends `Cache-Control: no-store`, so the browser does not show the signed-in person's
  address again on Back after a sign-out.

## 0.1.0-alpha.29 (2026-12-23)

### Added

- Storage ([docs/STORAGE.md](docs/STORAGE.md), `rwfw docs storage`). Files on named disks, declared in the
  `storage:` section of the config: `local` (a folder, written whole or not at all, with the container layer and
  the disk's identity checked at the boot), `s3` (AWS, R2 or another S3, its own client over `aws-sigv4`, behind
  the new cargo feature `s3` of `rwfw-core`) and `memory` (development and tests). Without the section nothing
  changes; with it the worker starts for the maintenance, and `build()`, `into_router()` and
  `desktop::attach` refuse an app that would run none. Keys: `default`, `pending_hours` (24), `ticket_minutes`
  (15), `url_minutes` (60), `max_file_mb` (10), `form_max_mb` (50), `upload_memory_mb` (256), `read_idle_secs`
  (30) and `open_tickets_per_user` (50). A `production.yaml` may change a disk's driver: the keys of the other
  driver, merged from `default.yaml`, are dropped, and a key that no driver has stops the boot. (R27)
- `state.storage.put(Put::new(folder, body))` or `Put::at(key, body)` writes in stream, counts the bytes and
  hashes them, and returns a `Pending`. `pending.claim_in(&tx)` makes it the app's in the transaction that
  saves the reference; an object not claimed (a rollback, a crash, an abandoned upload) is deleted by the
  maintenance after `pending_hours`. `delete_in(&tx, key)`, `delete_prefix_in` and `for_tenant(&scope)
  .delete_all_in` write the delete in the transaction, and the maintenance does it after the commit, until it
  can. A key never changes content: `put` never overwrites. Two core tables, from the migration
  `202612220002_create_rwfw_storage`: `rwfw_storage_pending` and `rwfw_storage_disks`. (R27)
- Reading: `get`, `get_range`, `head`, `exists`, `list`. Keys and locators (`<disk>:<key>`); `for_tenant(&scope)`
  holds a `Storage` to `tenants/<segment>/`. (R27)
- Serving: `url(key, Serve)` gives a signed URL that works for between half and all of `url_minutes`, the same
  URL for half of it (on S3, the provider's presigned `GET`; on a local disk, the route
  `/__rwfw/storage/<disk>/<key>` with `Range`, `ETag` and a 410 once expired); `respond(key, Serve, &headers)`
  serves through the app; `public_url(key)` for a disk with `public_url`. `Serve::attachment(name)`, `inline()`,
  `trusted()`, `.minutes(n)`, `.absolute()` and `.cache_public(..)`. A file is a download by default, with
  `nosniff` and `Content-Security-Policy: default-src 'none'; sandbox`; only the images of the inline list and
  PDF may be inline, and only when their bytes match the type; SVG, HTML and the like are always downloads.
  (R27)
- Direct upload: `state.storage.direct_upload(&scope, DirectUpload::new(folder, &request)..)` emits an
  `UploadTicket` (a presigned `PUT` on S3 with a disk that has `direct_upload: true`; a signed route on a local
  disk), and `confirm(&scope, &token)` gives the `Pending` to claim. `<x-upload name url>` and `upload.js` do the
  browser's part, with progress; an S3 disk with `direct_upload` adds its origin to the `connect-src` of
  `security.content_security_policy`. `StorageError::field("name")` shows an error on a form's field. A
  stream's refresh of the page (a message, or a gap of the bus) keeps the `<rwfw-upload>` as it is, with its
  token. (R27)
- `storage::Form`, an extractor that reads `multipart/form-data` in stream into the disk: `Rules`, `FileRule`
  (`max_mb`, `max_bytes`, `types`, `optional`, `max_count`) and `FormData` (`parse`, `text`, `fields`, `take`,
  `take_all`, `discard`). Limits: 64 KiB a text field, 1 MiB of text, 100 parts, `form_max_mb` for the body. An
  error of a field reads the rest of the body before the answer. The text fields come back as `old`, and `_back`
  is read. (R27)
- `StorageError` and `From<StorageError> for AppError`. `rwfw storage check [<disk>]` (`__rwfw storage:check`)
  writes, reads and deletes a probe on each disk and checks the bucket and its CORS; `/health` shows `storage`
  (`table`, `disks`, `expired`, `oldest_secs`, `failing`, `oldest_failing_secs`, `last_errors`, `gone_disks`).
  (R27)
- Tests: `app.storage()` (`TestStorage`) with `files`, `bytes`, `assert_stored`, `assert_missing`, `pending`,
  `assert_no_pending`, `upload`, `sweep`, `fail_next` and `fail_next_on`; `TestRequest::multipart(Multipart::new()
  .text(..).file(..).no_file(..))` and `TestRequest::csrf_in_body()`, which also sends the `_csrf` field of a
  `.form(..)` body. (R27)
- `AppError::Conflict` (409), `AppError::BadGateway` (502, the body says only `Bad gateway`) and
  `AppError::PayloadTooLarge` (413). `AppError` is `#[non_exhaustive]`, so nothing stops compiling, but a `match`
  of the app on it now sends the three to its `_` arm: add arms where the app maps errors itself. (R27)
- `rwfw new app` writes `config/default.yaml`, read in every environment and by the tests, with the `storage:`
  section commented (a `local` disk on `storage/files`); the swap of that disk to S3, commented, in
  `production.yaml`; the volume, commented, in `compose.yaml`; and `/storage/` in `.gitignore`. (R27)
- A new agent skill, `rwfw-storage`, and a rule in the AGENTS.md block. The dogfood: `/demo/files` with
  `<x-upload>`, `confirm` and `claim_in`, a plain multipart form read by `storage::Form`, and a delete button
  with `delete_in`, over the table `demo_files`; the export job of `/demo/export` writes its CSV (`put`, then
  `claim_in` in the job's transaction) and its page links it with `Serve::attachment`. (R27)

### Changed

- CSRF: a `multipart/form-data` form posted without the `X-CSRF-Token` header (no Turbo) is accepted when its
  first part is the right `_csrf` field and ends within the first 16 KiB of the body. Until now it was always a
  403. Any other order, a preamble, a repeated `boundary` or a stalled read is a 403 with `CSRF token missing: put
  the _csrf field first in a multipart form`. What passed before still passes. (R27)
- The core has a config section `storage`. A module named `storage` that reads a section of that name with
  `module_config` takes another name. A component `upload` of the app replaces the framework's. `/health` counts
  the mail, the notifications and the storage together, with 2 s each. (R27)
- On Postgres, `app.jobs()` runs each job in its transaction, as the worker does: `run_due()`, `drain()` and
  `perform(..)`. What the job writes through `ctx.db()` commits with its completion and goes back when it fails,
  `ctx.db().commit()` ends the transaction early, and the scope's settings are set in it. Until now the
  passes ran each command on its own: a job that wrote and then failed left its writes in a test, the scope's
  settings were not in the database, and `commit()` could not be tested. SQLite does not change.

### Fixed

- An app that uses `rwfw-core` by path and builds it without `testing` no longer gets a warning about the unused
  `notifications::database::all_of`.

## 0.1.0-alpha.28 (2026-12-21)

### Added

- Notifications ([docs/NOTIFICATIONS.md](docs/NOTIFICATIONS.md), `rwfw docs notifications`). A notification is
  a type with `#[notification(name = "shop.order_shipped")]` on its `impl Notification`: `via` picks the
  channels from the value and the recipient, `to_database` gives the bell's row, `to_mail` the mail, and
  `should_send` checks again in the worker. `state.notify.send_in(&db, to, n)` checks everything before any SQL,
  then, in one block on the sender's connection, reads the users' switches, writes the bell's rows and enqueues
  a job `notification:<name>` per recipient and channel outside the database; a notice on
  `rwfw.notifications.{user}` leaves with the commit. It returns `Sent { id, off, stored, queued, opted_out }`.
  Options: `mandatory`, `queue` (`notifications`), `attempts` (5), `backoff`, `timeout`, `sensitive` (on),
  `unscoped`, `when` and `renamed_from`. `Via::database()` and `Via::mail()` only compile for a type with the
  method. (R26)
- `Recipient::user(id)`, with `.locale(..)` and `.mail_to(address)`, and `Recipient::email(address)` for someone
  without an account; up to `notifications.max_recipients` per send, each once. `Notify::new(n).scope(..)`.
  (R26)
- `DatabaseMessage` (title, body, a `url` that is a path of the app, `data`, `about`) and three core tables, from
  the migration `202612220001_create_rwfw_notifications`: `rwfw_notifications`, `rwfw_notification_marks` and
  `rwfw_notification_prefs`. (R26)
- The mail of a notification: `MailOut::message(MailMessage::new(..).greeting(..).line(..).action(label, path)
  .closing(..))`, through the framework's Mailable `rwfw.notification` (templates
  `rwfw/mail/notification.{html,txt}.j2`, on only when a notification has `to_mail`), or `MailOut::mailable(m)`
  with a Mailable of the app. The job checks the switches again, finds the address in `auth_users` (or the one
  `mail_to` fixed) and hands the mail to `state.mail.send_in`; the ledger keeps the notification's name.
  Skips: `opted_out`, `should_send`, `no_user`, `unconfirmed`, `via_changed`, `no_message`; fatal:
  `invalid_url`, `recipient_mismatch`, `not_sensitive`. (R26)
- Channels of the app: `impl Channel` (`NAME`, `Message`, `send`) registered with
  `RwfwApp::notification_channel(..)`, and `impl To<C>` on a notification, sent with `Via::to::<C>()`. The job
  commits before `send`; `NotifyContext` gives `db`, `state`, `get`, `delivery`, `channel`, `attempt`,
  `is_last_attempt` and `idempotency_key`; `NotifyFailure::fatal` and `retry_in`. Outside production and the
  tests a channel needs `notifications.deliver: true`, or the boot stops. (R26)
- The bell, `<x-bell />`: a permanent `turbo-frame` from `GET /__rwfw/notifications/bell` (template
  `rwfw/notifications/bell.html.j2`), with the badge of the unseen ("99+"), the newest `notifications.bell_items`
  and "Mark all as read", reloaded alone by the user's channel. `POST /__rwfw/notifications/seen`, `/read` and
  `/{id}/read`; always `Cache-Control: private, no-store`; an empty frame without a session or for a pending
  user. `bell.js` marks seen on opening, holds the reload while open, and reloads a bell older than 60 s on a
  visit and when the tab comes back; `bell.css` with `rwfw-bell-up` and `rwfw-bell-start`. The template
  function `rwfw_bell()` and the filter `local_path`. (R26)
- The framework's channel `rwfw.notifications.{user}`, declared only when a notification has `to_database`;
  the admitted user of the session is the parameter's. (R26)
- Preferences: `state.notify.catalog()`, `preferences(..)` (with `Origin` and `locked`), `set_preference(..)`
  (also `*`, every notification of a channel) and `clear_preference(..)`. A `mandatory` notification ignores
  them. (R26)
- The read API: `unseen`, `list` with `Feed::first(n).after(mark).tenant(..)` (`FeedPage`, `Mark`),
  `mark_seen`, `mark_read` (`Read { url }`) and `mark_all_read`; forgetting: `forget_user`, `forget_member` and
  `forget_about`. (R26)
- `notifications.*` config: `keep_days` (90), `bell_items` (10), `max_recipients` (1000) and `deliver`. The
  worker's maintenance deletes the rows past `keep_days`; `/health` shows `notifications: { table, waiting,
  oldest_secs }`; the boot warns about the switches of names no notification has. (R26)
- `<x-stream frame="id">`: a message on the channel reloads that `turbo-frame[src]` alone, never the page,
  spread over up to 2 s, held during a visit and at most once per 2 s; the event `rwfw:before-frame-reload`
  can cancel it; the frame's token does not age the page. Documented in STREAMS.md, "Frames". (R26)
- `From<NotifyError> for AppError`: a refused preference is a 400. `rwfw_core::notification`, the macro.
  (R26)
- Tests: `app.notifications()` (`TestNotifications`) with `assert_notified`, `assert_notified_where`,
  `assert_not_notified`, `assert_nothing_notified`, `stored`, `assert_stored`, `outcomes` (`NotificationRun`),
  `assert_skipped`, `render` (`RenderedNotification`, `RenderedRow`) and `handle`. A send counts while a row or
  a job of it exists. A `Recipient::user` without a row in `auth_users` fails the test. (R26)
- A new agent skill, `rwfw-notifications`; `rwfw-events` points to it. `rwfw new module` writes
  `src/notifications.rs`. (R26)
- The dogfood: the export of mod-demo ends with the notification `demo.export_ready` to the user who asked,
  in the bell and by mail; the page `/demo/notifications` turns its switches; the layout has `<x-bell />`.
  (R26)

### Changed

- The layout of `rwfw new app` has `<x-bell />` by the user's name: it renders nothing in an app without a
  notification in the bell. (R26)
- The job prefix `notification:` belongs to the framework: a `#[job(name = "notification:..")]` does not
  compile. (R26)
- mod-demo: `ExportDemo` and `ExportFinished` gain `user: Option<Uuid>`; the queued listener
  `demo.export_ready_mail` is gone (its jobs still in a queue end as unknown); the Mailable
  `demo.export_ready` is `sensitive`. (R26)

## 0.1.0-alpha.27 (2026-12-21)

### Added

- Sockets for devices ([docs/SOCKETS.md](docs/SOCKETS.md), `rwfw docs sockets`). `streams::Socket`, an
  extractor, opens a WebSocket on a route of the app, behind the route's own authentication:
  `socket.channels(..).key("device:7").user(..).scope(..).presence(..).with(identity).on("name", handler)
  .recheck(..)` (or `.no_recheck()`) `.response()`. The key is required: it holds the slots (2 per key by
  default, the newest wins within the key), the rate of opens, `recheck_key`, the presence and the log. A
  socket of calls only needs no channel. Before the upgrade: 403 for a foreign origin and for a `Cookie` with
  neither `Origin` nor `Sec-Fetch-Site`; 500 for a mistake of the route (no key, a call name used twice or
  starting with `rwfw.`, a channel no pattern matches). (R25)
- The socket's protocol, JSON text frames: `open`, `message`, `resync`, `tick`, `reply` and `stop` from the
  server; `ping` and `{"call", "ref", "data"}` from the client. Close codes 4000 `invalid`, 4001
  `signed_out`, 4003 `denied`, 4008 `slow`, 4012 `renew`, 4029 `full`, and 1009 and 1007; the server waits 2 s
  for the client's Close. The client's text is its sign of life (35 s by default); the server's Ping runs on a
  timer of its own and its Pong does not count. (R25)
- Calls: `.on("wired.pending", handler)` with `async fn(Call<I>, T) -> Result<O, AppError>`. Each runs as a
  request: `call.db()` is a `ScopedDb` with the socket's scope, committed on `Ok` and rolled back on an error,
  a panic or a reply over `streams.socket_max_reply_bytes`; one at a time per connection, in order; a queue of
  `socket_queue` calls and 128 KiB, a rate per key, a limit of calls in flight on the instance; the route's
  check again before a call when the last one is older than `socket_call_recheck_secs`; 504 past
  `socket_call_secs` while the handler runs on; at a stop the call in flight answers before the `stop` and the
  queued ones get 503 `closing`. The errors are replies: 404 `unknown call`, 422 `invalid data` with `field`
  and `kind`, 503 `busy` / `closing` / `recheck failed`, 429 with `retry`, 403 `revoked`. (R25)
- Presence: `.presence(channels)` on the socket and on `streams::Data` keeps the key online in the new table
  `rwfw_presence` (core migration `202612210001_create_rwfw_presence`), written by one actor per instance in
  rounds: the entries and the sweep tell the channels, a departure keeps the row `streams.presence_grace_secs`
  more, a row another instance swept comes back, and the "now" is the database's. Reads:
  `state.streams.online(&db, key)`, `connected` and `online_keys`; `call.presence().channels(..)` changes the
  channels a key tells. Every web instance sweeps at boot. (R25)
- `streams.*` keys `socket_max_message_bytes`, `socket_max_reply_bytes`, `socket_queue`,
  `socket_calls_per_minute`, `socket_calls_in_flight`, `socket_call_secs`, `socket_call_recheck_secs`,
  `socket_drain_secs`, `socket_write_secs`, `socket_max_per_key`, `presence_ttl_secs` and
  `presence_grace_secs`, each with its range. `/health` shows `streams.sockets` and `streams.presence`. (R25)
- `AppError::parts()`: the status, the JSON body and the wait of an error's answer, which a socket's reply
  uses. (R25)
- Tests: `app.socket(path)` (`SocketRequest`, `TestSocket`, `CallError`, `Closed`, `Refused`) opens a real
  WebSocket on the served app; `app.streams()` (`TestStreams`) runs the presence's rounds, with
  `assert_online`, `assert_connected` and `assert_offline`. (R25)
- A new agent skill, `rwfw-sockets`; `rwfw-streams` points to it. DISTRIBUTION.md: sockets behind a proxy.
  (R25)
- The dogfood: mod-demo has a fake device, with its Bearer token, a socket with `demo.hello`, `demo.pending`
  and `demo.done`, its presence on the page `/demo/devices`, a job sent to it and its revocation. (R25)

### Changed

- On SIGTERM, `process::serve` waits for the sockets after it closes the bus (each gets `stop` `renew` and
  4012), up to `streams.socket_drain_secs` + 2 s, then leaves the instance's presence rows `closing` for the
  grace. (R25)
- `rwfw-core` turns on axum's `ws` feature and depends on `tungstenite` and `futures-util`; the `testing`
  feature adds `tokio-tungstenite`. (R25)

### Fixed

- `streams.max_total: auto` gave a ceiling of one stream to an app whose channels were all `rules::nobody`
  (the ones `streams::Data` serves): it reads the open files when the app declares any channel, and at the
  first stream when it declares none. (R25)

## 0.1.0-alpha.26 (2026-12-20)

### Added

- Events ([docs/EVENTS.md](docs/EVENTS.md), `rwfw docs events`). `#[derive(Event)]` with
  `#[event(broadcast = "shop.orders.{order_id}", id = order_id, name = "..")]` (up to 8 `broadcast`s, each
  parameter a field, checked at compile time; each channel checked at boot), and
  `state.dispatch(&db, event)` on any connection `enqueue_in` takes. The dispatch runs the event's listeners
  in a savepoint of the connection's transaction (or a transaction of its own on the pool and on SQLite),
  enqueues its queued listeners there, and publishes its `broadcast`s with `publish_in` after them. Exports:
  `rwfw_core::events::{Event, EventContext, EventDb, EventError, MAX_DEPTH}` and `rwfw_core::listener`. (R24)
- Listeners: `#[listener(name = "shop.record_shipment")]` on an
  `async fn(&E, &EventContext<'_>) -> Result<(), impl Into<AppError>>` runs in the dispatch's transaction, in
  the order of the names; `#[listener(queued, name = "..", queue, attempts, backoff, timeout, unique,
  sensitive, when)]` on an `async fn(E, JobContext) -> Result<(), impl Into<JobError>>` is a job named
  `listener:<name>`, enqueued with the dispatch's scope and run by the worker after the commit. Two
  listeners with one name stop the boot. (R24)
- A dispatch catches a listener that swallowed an SQL error on Postgres (`EventError::Aborted`) and a chain of
  dispatches from listeners deeper than 8, through the queue too (`EventError::Depth`). A listener that takes
  over 1 s logs a `warn`. (R24)
- Blocks of a live page: `<x-stream :channel=".." block="posts" />` makes the refresh ask for the template's
  block `posts` alone (`X-Rwfw-Block`), when every channel of the refresh has a block on the page. The `View`
  answers with one `<template data-rwfw-block>` per block when each is one element whose `id` is its name,
  is in the rendered page as it is, and has the only element with that `id`; otherwise with the whole page,
  and says why in the log (`rwfw::streams`, `info` the first time). The script applies each block by morph,
  keeping the field in focus and what was typed, and leaves the rest of the page alone. (R24)
- The `rwfw-refresh` event names the channels that changed, `{"c":["shop.board"]}`, or is of everything,
  `1` (a gap, the opening, a stop, past 32 channels). (R24)
- `stream.js` holds a refresh while a form of the tab is in flight (30 s at most) and drops the answer of a
  refresh that arrives after a visit or a form started. (R24)
- Tests: `app.events()` (`assert_dispatched`, `assert_dispatched_where`, `assert_dispatched_times`,
  `assert_not_dispatched`, `assert_nothing_dispatched`, `assert_dispatched_undone`, `assert_listener_queued`),
  which records each dispatch and whether it held; `TestJobs::assert_enqueued_named(name)`;
  `StreamEvent::channels()`; `TestRequest::blocks(&[..])`, `TestResponse::block(name)` and
  `assert_full_page()`. (R24)
- `rwfw new module` writes `src/events.rs` and `src/listeners.rs`, declared in `lib.rs`. A new agent skill,
  `rwfw-events`, and the block's rule that a follow-up of a write is a listener, not a copied call. (R24)
- The dogfood: the blog dispatches `PostCreated`, `PostUpdated` and `PostDeleted`; its list refreshes the
  block `posts`, and a post's page listens to `blog.posts.{post_id}`. `demo.export` ends with
  `ExportFinished`: `demo.mark_finished` writes `finished_at` in the job's transaction, and the queued
  `demo.export_ready_mail` sends the mail. (R24)

### Changed

- Every `View` answer has `Vary: Turbo-Frame` and `Vary: X-Rwfw-Block` (it had `Vary: Turbo-Frame`), and the
  answer to a request with `X-Rwfw-Refresh` or `X-Rwfw-Block` has `Cache-Control: private, no-store`, over
  the handler's own. (R24)
- The job names that start with `listener:` are the framework's: `#[job(name = "listener:..")]` does not
  compile, and the registry refuses them. (R24)
- mod-demo: the mail `demo.export_ready` goes from the queued listener `demo.export_ready_mail` instead of the
  body of `demo.export`; the table `demo_exports` gains `finished_at` (migration `202612200002`). (R24)
- The blog's edit and delete publish on `blog.posts` too, and the edit on `blog.posts.{post_id}`, a new
  channel (`rules::anyone`). (R24)

## 0.1.0-alpha.25 (2026-12-20)

### Added

- Live pages ([docs/STREAMS.md](docs/STREAMS.md), `rwfw docs streams`). A module declares its channels and who
  may listen in `src/channels.rs` (`c.channel("shop.orders.{id}", rule)`, with `rules::anyone`,
  `authenticated`, `can(permission)`, `nobody` or an `async fn(Listen) -> Result<bool, AppError>`), handed over
  by the new `Module::channels` hook; an app declares its own with `RwfwApp::channels`. A page listens with
  `<x-stream :channel="channel('shop.orders.{id}', id=order.id)" />`; a message on the channel makes the page
  GET itself again and Turbo morphs it, keeping the field in focus and what was typed. (R23)
- `channel('pattern', **params)` in templates gives a signed token of the channel, checked at boot like
  `route()`; a page that calls it is `Cache-Control: private` unless the handler set its own.
  `rwfw_core::channel!("pattern", params..)` gives a `ChannelName` to publish on, its parameters checked at
  compile time and its pattern at boot. (R23)
- One endpoint, `GET /__rwfw/stream`, for every channel of a tab: it checks the origin, the token, the
  session's user and the rules, holds slots per user, per address and per instance (`streams.max_*`), limits the
  rate of openings, ticks every 15 s, ends each stream after `streams.max_lifetime_secs`, and answers every
  refusal with a 200 and a `rwfw-stop` event the script understands. (R23)
- The framework's first component, `components/stream` (`<x-stream>`), and its script
  `/__rwfw/assets/stream.js`, a module from the same origin that runs under the strict CSP. `rwfw_asset(name)`
  in templates gives a framework file's versioned URL. (R23)
- Revocation: open streams check their session and rules every `streams.recheck_secs`, and within 2 s of a
  notice. The logout publishes `auth.signed_out` (`rwfw_core::streams::SIGNED_OUT`) with the user's id;
  `rwfw_core::streams::{recheck_user, recheck_all, recheck_key}` tell the streams that someone's access
  changed. (R23)
- "Changed since": the bus remembers the last instant of each channel (`bus.history_secs`, 600;
  `bus.history_max`, 100,000), so a stream that opens after a message refreshes its page at once.
  `/health` gains `streams.open`, `streams.refreshes_per_second` and `streams.known_since`. (R23)
- `rwfw_core::streams::Data`, an extractor that serves the same protocol from a route of the app, behind its own
  authentication, for a desktop, a phone or a page without Turbo: each message as an event with the channel and
  the id, and `rwfw-resync` when the client is behind. `.response()` exists only after `.recheck(f)` or
  `.no_recheck()`. `streams::now_ms()` gives the server's instant for a client's `since`. (R23)
- The `streams:` section of the config (`tick_secs`, `recheck_secs`, `max_lifetime_secs`,
  `hidden_close_secs`, `refresh_min_ms`, `max_per_user`, `max_per_ip`, `max_total`, `max_channels`), each
  checked against its range at boot. (R23)
- Tests: `app.stream(&[&token])` (`.since`, `.back`, `.retry`, `.header`, `.same_origin`, `.open`),
  `app.data_stream(path)`, `app.channel_token(pattern, params, user)` and `TestStream` (`next_event`,
  `wait_for`, `assert_refresh`, `assert_stopped`, `assert_quiet`, `next_message`), over a real connection to
  one `serve()` of the app. (R23)
- `rwfw new module` writes `src/channels.rs` and the `channels` hook. A new agent skill, `rwfw-streams`. (R23)
- The dogfood's blog list is a live page on `blog.posts`; mod-demo gains the table `demo_exports` and the
  page `/demo/exports/{id}`, which follows the `demo.export` job live on `demo.exports.{id}`. (R23)

### Changed

- `rwfw_core::auth::delete_session` returns the user id of the session it deleted
  (`anyhow::Result<Option<Uuid>>`). (R23)
- The logout publishes `auth.signed_out` on the bus. (R23)
- A GET with `X-Rwfw-Refresh` (a live page's refresh) leaves the flash for the page, as a prefetch does.
  (R23)
- The framework's templates may now include `components/stream/index.html.j2`: an app's own file of that name
  overrides `<x-stream>`. (R23)
- When an app declares a channel, the boot raises the process's soft open-files limit to the hard one (Unix),
  and `streams.max_total: auto` is 80% of it. Without `RWFW_SECRET_KEY`, an `env` of `production` (or another
  declared `env` other than `development` and `test`) with a channel that is not `nobody` stops the boot.
  With SQLite, channels and a `role` other than `all`, the boot warns. (R23)
- The livereload's stream sends a `generation` event first and an id on each change, and the
  `dev-livereload.js` of the dogfood and of `rwfw new app` reloads only when the generation changed, and
  closes its connection 5 s after the tab is hidden. The old script still works. (R23)
- mod-demo: `POST /demo/export` writes a row in `demo_exports` and answers 303 to `/demo/exports/{id}`
  (it answered 202 with JSON), and the job publishes its progress on `demo.exports.{id}` (it was
  `demo.export`). The `demo.export_ready` mail links to that page. (R23)
- `rwfw-tauri`: the shell gives the app a random key for the streams on each run, and `shutdown` waits for the
  server at most `JOIN_DEADLINE` (8 s), then aborts it. (R23)

### Removed

- The blog's hand-written SSE route `GET /blog/posts/stream` and the const `blog::POSTS_CHANNEL`: the list
  uses `<x-stream>`. (R23)

### Known issues

- On a server without `RWFW_ENV` and without `RWFW_SECRET_KEY`, the `env` falls back to `development`, and
  the reactive components sign their tokens with a key derived from the working directory (`/app`, say),
  which anyone can compute. This is older than R23 and belongs to the reactive components; the streams do not
  use it (without a secret and without a declared `env`, their key is random per process). Set
  `RWFW_ENV` and `RWFW_SECRET_KEY` on every server.
- The bus does not reserve the prefix `rwfw.` (`rwfw.jobs` publishes there); `channels.rs` refuses it.

## 0.1.0-alpha.24 (2026-12-19)

### Added

- Password reset in mod-auth, with `auth.password_reset: true` ([docs/AUTH.md](docs/AUTH.md)):
  `/auth/password/forgot` answers the same with and without an account, and the worker mails
  `auth.password_reset` (or `auth.sso_only` to an account that signs in only by SSO, unless
  `auth.password_reset_for_sso`); `/auth/password/reset/{token}` sets the password, writes the mark, signs
  every session out and mails `auth.password_changed`. The login page links "Forgot your password?".
  (R22a)
- Invites, with `auth.invites: true`: `mod_auth::accounts::create_without_password` and
  `mod_auth::links::send_invite`, and `links::send_password_reset` and `links::send_email_confirmation`
  for an app's own flows, all in the caller's transaction. (R22a)
- The confirmation of the email, `auth.email_confirmation: off | optional | required`. With it on, sign-up
  goes through the worker and answers the same with and without an account; in `required` the account is
  made when the link is opened, and a signed-in user without the mark is a `PendingUser`, sent to
  `/auth/email/pending`. Pages `/auth/email/pending`, `/sent`, `/resend` and `/confirm/{token}`. (R22a)
- The change of email, with `auth.email_change: true`: `/auth/email/change` mails a link to the new
  address, and the old address gets a link that undoes the change for 7 days and asks for a new password
  (`/auth/email/revert/{token}`). (R22a)
- JSON answers on every route of those flows, for a SPA on the same origin or a native app, and
  `auth.links` to point the mails' links at another front. (R22a)
- Nine Mailables in mod-auth (`auth.password_reset`, `auth.sso_only`, `auth.password_changed`,
  `auth.invite`, `auth.email_confirmation`, `auth.account_exists`, `auth.email_change`,
  `auth.email_change_requested`, `auth.email_changed`) and the job `auth.link_request`, all on only while
  their switch is. (R22a)
- Ten rate limits in mod-auth: `auth.password.forgot.ip`, `auth.password.forgot.email`,
  `auth.password.reset.ip`, `auth.register.email`, `auth.email.confirm.ip`, `auth.email.resend.ip`,
  `auth.email.resend.email`, `auth.email.change.user`, `auth.email.revert.ip` and `auth.mail.to` (the
  mails asked by anybody, per recipient). (R22a)
- `rwfw auth send-reset <email>` and `rwfw auth confirm-email <email>`, run in the app's binary as
  `__rwfw auth:*`. (R22a)
- `#[mailable(when = path)]` and `#[job(when = path)]`: a `fn(&AppConfig) -> bool` that turns a type on
  or off by the config. A type that is off is out of the worker, of the boot's demands (transport,
  `app.url`, templates) and of the desktop's check; `send_in` answers `MailSendError::Off` and
  `enqueue_in` `QueueError::Off`; its schedule does not fire (`schedule:list` shows `off`); the
  maintenance kills its jobs still in the queue, with `dead_reason` `off` ([docs/MAIL.md](docs/MAIL.md),
  [docs/JOBS.md](docs/JOBS.md)). (R22a)
- Module hooks: `check` (before the app is built and before a command), `boot` (with the state ready),
  `commands` (`<module>:<command>`, with `CommandContext`), `templates` and `provide` (a value in the
  state, read by `CommandContext::get`) ([docs/MODULES.md](docs/MODULES.md)). (R22a)
- `rwfw_macros::embed_templates!("web/templates")` compiles a module's templates into its crate. They are
  a layer of the template lookup, under the namespace, below the app's templates (on disk and embedded)
  and above the framework's. (R22a)
- In `rwfw_core::auth`: the extractors `Verified` (the mark required) and `SignedIn` (a pending user too),
  `PendingUser`, `admit`, `pending_refusal`, `EmailConfirmation`, `revoke_sessions`,
  `credentials_changed_at`, `mark_credentials_changed`, `random_token`, `token_hash`, `keyed_hash`,
  `email_key`, `email_to_store`, `find_user_id_by_email_key` and `users_with_email_key`. The shared props
  gain `auth.user.email_verified`. (R22a)
- `Delivery::expire_after(d)`, `rwfw_core::view::wants_json`, `rwfw_core::sql::{get_time, get_bool}`. (R22a)
- Tests: `UserFactory::unverified()`, `CurrentUser::new(..)` with `.verified(..)`, `.roles(..)` and
  `.permissions(..)`, and `TestApp::state()`. (R22a)

### Changed

- mod-auth's migrations `202612180001` (`auth_users.email_verified_at`, `credentials_changed_at` and the
  table `auth_tokens`) and `202612180002` (an index on `lower(email)`, built `CONCURRENTLY` on Postgres).
  The boot stops without `auth_users.email_verified_at`: run `migrate` before serving. (R22a)
- `CurrentUser` gains `email_verified` and is `#[non_exhaustive]`: code that builds one calls
  `CurrentUser::new`. Its JSON and `SharedAuthUser` gain the field. In `required`, a user without the mark
  is no longer a `CurrentUser` in the request. (R22a)
- Every email is stored with its domain in canonical form (punycode, lowercase), and sign-in, sign-up,
  the reset and SSO look an email up by `email_key`. (R22a)
- SSO no longer links an identity to an existing account by the email alone: the provider must have
  confirmed the email, and the account must have the mark, have no password, or be the one the browser is
  signed in to ([docs/SSO.md](docs/SSO.md)). The OIDC `state` is tied to the browser by the cookie
  `rwfw_sso_state`: a sign-in started before the deploy fails once. (R22a)
- An `auth:` section that does not read stops the boot, with the key; it used to turn the sign-in routes
  off. A time out of its range, an invalid `auth.links`, and a mode of `auth.email_confirmation` other than
  `off` without mod-auth also stop it. In production, a link feature on without `RWFW_SECRET_KEY` stops
  it. (R22a)
- With the confirmation on, sign-up no longer signs in at once nor says "Email already taken", on submit
  or in the live check. (R22a)
- `rwfw auth create-admin` looks the account up by `email_key` and refuses two; it gives the mark to the
  account it creates, and to one it promotes with `--update-password`, which now also signs its sessions
  out and writes `credentials_changed_at`. (R22a)
- The session and user functions of `rwfw_core::auth` (`create_session`, `delete_session`,
  `find_user_by_id`, `ensure_admin_user`, `assign_role`, `user_count`) take `&impl ConnectionTrait`. (R22a)
- `Layers` is `#[non_exhaustive]`, built with `Layers::new` and `with_modules`. (R22a)
- mod-auth: `models::user::Model` and `ActiveModel` gain `email_verified_at`; `AuthConfig` gains fields
  and is `#[non_exhaustive]`; `UserRepository::find_by_email` and `RegisterUserUseCase::execute` go by
  `email_key`. The three `return_to` of mod-auth go through `rwfw_core::flash::local_path`. (R22a)
- mod-auth's pages and mails are compiled into its crate. `rwfw new app` no longer copies
  `auth/login.html.j2` and `auth/register.html.j2` into the app, and turns on `password_reset`, `invites`,
  `email_confirmation: required` and `email_change` in `development.yaml` and `production.yaml`; its
  `--tauri` shell turns the four off, and now writes `src-tauri/icons/icon.png`, without which it did not
  build. `rwfw new module` writes `build.rs` and `fn templates()`. (R22a)
- The boot's message for mail without a transport names the Mailables; `mail::boot::check_table` remembers
  the table it found, so a `send_in` in a transaction on SQLite no longer waits for the one connection.
  (R22a)
- `rwfw_tauri::desktop::attach_app` refuses only a binary with a Mailable that is on. (R22a)

### Removed

- `OauthRepository::resolve_or_create_user`: the callback resolves the identity in
  `mod_auth::sso::resolve`. (R22a)

## 0.1.0-alpha.23 (2026-12-14)

### Added

- Mail, `state.mail` ([docs/MAIL.md](docs/MAIL.md)). A Mailable is a type with `#[mailable(name = "..")]` on
  its `impl Mailable`: `envelope`, `context` (in the worker, with `MailContext`: `db()`, `attach(..)`..),
  `preview`, `locale` and `failed`. `state.mail.send_in(&db, mail)` enqueues it in the sender's transaction,
  with `Delivery` for `delay`, `run_at` and `scope`; everything is checked before any SQL. (R22)
- Each Mailable is the job `mail:<name>` (queue `mail`, 10 attempts, a 5 min timeout, `expire` 24 h,
  `sensitive` by default), registered by `JobRegistration::mailable`. (R22)
- Templates `<module>/mail/<name>.html.j2` and/or `.txt.j2`, per language (`pt-BR`, then `pt`, then the
  base), over the framework's `rwfw/mail/layout.html.j2` and `.txt.j2`; the text part made from the HTML
  when there is no `.txt.j2`; the CSS inlined with the media queries kept; `route()`, `asset()` and the new
  `absolute_url()` absolute in a mail. (R22)
- The message: `Envelope` (`to`, `also_to`, `cc`, `bcc`, `subject`, `from`, `reply_to`, `header`),
  `Address` (Punycode domains, names that round-trip), a stable `Message-ID`, `Auto-Submitted`, attachments,
  quoted-printable or base64 parts. (R22)
- Transports in `mail.transports`, tried in the order of `mail.send_by`: `smtp` (lettre's connection driven
  step by step, a deadline on each step, STARTTLS that never falls back), `ses` (API v2, SigV4, behind the
  feature `ses`), `log`, `memory`, and a transport of the app (`Transport`, `RwfwApp::mail_transport`).
  Failover by the class of each failure (not taken, asked to wait, deferred, uncertain, refused recipients,
  refused message), and an outbound budget `rwfw.mail.<name>` per transport with a circuit breaker. (R22)
- The ledger `rwfw_mails`: one row per mail, with its state, transport, provider id and last error;
  `sending` written at the point of no return, so an uncertain send follows `on_uncertain` (`resend` or
  `skip`); reconciliation of the jobs that ended outside the worker, and retention by `mail.keep_days`. (R22)
- `failed(self, ctx, failure)` when a mail dies, with `MailFailure::maybe_delivered()`. (R22)
- Staging: `mail.redirect_to`, `mail.redirect_header`, `mail.allow_domains`, and `mail.deliver` for the
  safety net outside production. (R22)
- Development: `/__rwfw/mail` (each Mailable's preview, in the declared development and on the loopback
  only), the implicit `log` transport, and Mailpit in the `compose.dev.yaml` of `rwfw new app`. (R22)
- `rwfw mail list|show|retry|send-test`, run in the app's binary as `__rwfw mail:*`. (R22)
- `/health` gains `mail` (the transports and the overdue mails); the worker warns while mails are overdue.
  (R22)
- Tests: `app.mail()` (`assert_queued`, `assert_sent`, `last_to`, `render`, `fail_next`, `transport(name)`,
  `ledger(id)`), with every transport a `memory` under the harness. (R22)
- The `rwfw-mail` skill and `rwfw docs mail`. (R22)

### Changed

- The core migration `202612140002_create_rwfw_mails` makes the ledger. (R22)
- `app.url` is required when the binary has a Mailable, outside the declared development (where it is
  `http://localhost:{port}`) and the tests (`http://localhost`). (R22)
- The `mail:` job prefix belongs to the Mailables: `#[job(name = "mail:..")]` does not compile. (R22)
- The `mail:` key of the config belongs to the framework: the boot reads it in every app, with or without a
  Mailable, and a key it does not know stops the boot. (R22)
- `rwfw jobs retry` of a `mail:` job puts its ledger row back in the queue, in the same transaction. (R22)
- The framework's templates (`rwfw/mail/*`, `rwfw/dev/*`) are compiled into rwfw-core, under the app's and
  the modules' templates, which may replace them. (R22)
- `AppState` gains `mail`. (R22)
- The log filter gains `lettre=error`, unless the app's level mentions `lettre`. (R22)
- `rwfw_tauri::desktop::attach_app` refuses a binary with a Mailable: mail is not supported on desktop yet.
  (R22)
- `rwfw new app` writes Mailpit and a `mail:` section for Postgres apps, and a commented `mail:` in
  `production.yaml`; `rwfw new module` writes `src/mail.rs`, `web/templates/mail/` and `serde` in the
  module's `Cargo.toml`. (R22)
- New dependencies of rwfw-core: `lettre` 0.11.26 (TLS on ring), `html2text` 0.17, `css-inline` 0.27, `idna`;
  `aws-sigv4` with the feature `ses`; `uuid` with `v7`. (R22)

### Removed

- `security.rate_limit`, `RateLimiter` and `rate_limit_middleware`, deprecated in 0.1.0-alpha.22. A config
  with `security.rate_limit.enabled: true` stops the boot; with `enabled: false` it warns. (R22)

## 0.1.0-alpha.22 (2026-12-14)

### Added

- The cache, `state.cache` ([docs/CACHE.md](docs/CACHE.md)): `get`, `put`, `remember` (one load per key in
  each instance, `.stale(d)` to serve the old value while one task reloads and while the source is down,
  `.load_timeout(d)`, a ttl shortened by up to 10% at random), `forget` (a tombstone, so a load that began
  before it does not write the old value back), `forget_prefix`, `for_tenant(&scope)` and `local()`. The
  `database` driver keeps the entries in `rwfw_cache`, shared by the instances; `memory` and `local()` in
  the process. A database that fails is a miss, never an error. (R21)
- Rate limits, `state.limits` ([docs/LIMITS.md](docs/LIMITS.md)), declared in code with
  `l.rate(name, n, period)` in `Module::limits` (a new method, empty by default) or `RwfwApp::limits(|l| ..)`,
  and checked at the boot. GCRA with a burst; `hit`, `hit_n`, `hit_ip`, `hit_with_ip`, `check`, `reset`,
  `reset_with_ip` and `Hit::undo`; `.sensitive()` keys stored as an HMAC of the app's `secret_key`;
  `.on_error(Fail::Open | Fail::Closed)`; the `database` driver (`rwfw_rate_limits`, shared by the
  instances) and `memory`. `limits::layer(name, By::Ip | By::User)` limits a whole route. `?` on a
  `Limited` answers 429 with `Retry-After`. (R21)
- Outbound budgets, `state.budgets`: `l.budget(name)` with `.rate(..)`, `.concurrency(n)` (leased slots
  across instances), a pause on `Retry-After` up to `.max_pause(..)`, `.circuit(n, within, open_for)` with
  one probe, and `.spend_per_day(x)` / `.spend_per_month(x)` in a time zone, reserved before the call and
  settled after it. `acquire()` with `.cost`, `.weight`, `.partition` and `.max_wait`, safe to cancel;
  `Permit::finish(Outcome)`, `Outcome::from_parts(status, headers)`, `budget::retry_after(&headers)`,
  `acquire_all` in name order. A refusal answers 503 with `Retry-After` in a request. (R21)
- In a job, a `Refused` or a `Limited` anywhere in the error's chain makes the job wait until `retry_at`
  without spending an attempt nor a snooze; `JobError::wait_until(at)` does it by hand. Each wait counts in
  `rwfw_jobs.waits`, and past `jobs.max_waits` (10,000) the job dies. (R21)
- `rwfw_core::client_ip::ClientIp`: the client's address from the socket and `X-Forwarded-For` (every line,
  from the right) through trusted proxies, the private ranges by default or `server.trusted_proxies`; the
  key of an IPv6 address groups by `limits.ipv6_prefix` (56). `/health` counts the clients by source. (R21)
- mod-auth limits sign-in, sign-up and SSO by default: `auth.login.ip` (20 a minute), `auth.login.email_ip`
  (5 per 15 min), `auth.login.email` (100 an hour), `auth.register.ip`, `auth.register.check.ip` and
  `auth.sso.ip`, all changeable in `limits.rates`. A sign-in takes its slots before the password is
  checked; a refusal goes back to the form with the wait. (R21)
- `rwfw_core::auth::verify_password_async` and `hash_password_async`: Argon2 off the async runtime, one per
  CPU, a 503 with more than 4 × CPUs waiting. (R21)
- `rwfw cache clear|prune`, `rwfw limits show|reset|prune` and `rwfw budgets show|resume`, run in the app's
  binary as `__rwfw cache:*`, `limits:*` and `budgets:*`. (R21)
- The config sections `cache` and `limits`, `server.trusted_proxies`, `database.service_connections` (the
  pool of the cache, the limits and the budgets on Postgres, 4 by default) and `jobs.max_waits`. (R21)
- `/health` gains `client_ip`, `cache`, `limits` and `budgets`. (R21)
- Tests: `app.cache()`, `app.limits()`, `app.budgets()`, `TestRequest::from_ip` (a request comes from
  `192.0.2.10`), and `assert_waiting` in `app.jobs()`. (R21)
- The `rwfw-cache` and `rwfw-limits` skills, and `rwfw docs cache` and `rwfw docs limits`. (R21)

### Changed

- The core migration `202612140001_create_rwfw_cache_and_limits` makes six tables and adds
  `rwfw_jobs.waits`. The boot logs the core migrations a database lacks: "core migrations pending (..):
  run `migrate` before serving this version". An enqueue into an older `rwfw_jobs` says "the rwfw_jobs
  table is older than this rwfw: run `migrate`". (R21)
- `AppError` is `#[non_exhaustive]` and gains `TooManyRequests` and `Unavailable`. Its
  `From<anyhow::Error>` returns the `AppError` inside, and finds a `Limited` or a `Refused` anywhere in
  the chain. (R21)
- `RWFW_SECRET_KEY` is read, as the docs always said, besides `RWFW__SECRET_KEY`; both set with different
  values stop the boot, and so does an empty `RWFW__SECRET_KEY` that would hide it. (R21)
- mod-auth: `AuthStrategy::authenticate` returns `Result<AuthResult, AuthError>` (`InvalidCredentials` or
  `Infra`), so a failure of the database is no longer "Invalid email or password". An email without an
  account checks the password against a fake hash. The OIDC discovery and keys stay in `cache.local()` for
  an hour and serve for a day while the identity provider is down; a key the provider rotated is fetched
  again, at most once a minute; its HTTP client has a 10 s timeout. (R21)
- `security.rate_limit` is deprecated: with `enabled: true` the boot declares the limit
  `rwfw.security.auth` on `/auth/*`, by the client's address, across instances, with a JSON 429.
  `RateLimiter` and `rate_limit_middleware` are `#[deprecated]`; all three go away in 0.1.0-alpha.23. (R21)
- `rwfw new module` writes `src/limits.rs` and wires it in `Module::limits`; `rwfw new app` no longer
  writes `security.rate_limit`. (R21)
- `rust-version` is 1.95. (R21)

## 0.1.0-alpha.21 (2026-12-13)

### Added

- Schedules, `rwfw_core::schedule` ([docs/SCHEDULE.md](docs/SCHEDULE.md)). Declared in code with
  `s.job(value).every(15.minutes())` or `.cron("0 3 * * *").tz("America/Sao_Paulo")`, in
  `Module::schedule` (a new method, empty by default) or `RwfwApp::schedule(|s| ..)`. The worker enqueues
  each time once across every instance: a mark per schedule in `rwfw_schedules`, locked and moved in the
  transaction of the enqueue. `every` counts from the epoch, from 1 s to under a day; `cron` is the
  five-field Unix cron (`croner`), in a time zone of the tz database built into the binary (`jiff`), with
  its daylight saving time. (R20)
- `Missed::Once` (default), `Skip` and `All { max }` for the times missed while no worker ran;
  `Overlap::Skip` (default) and `Allow` for a time that comes while the last job waits or runs. Under
  `Skip`, a job waiting for the retry of a failure runs at the schedule's next time instead. (R20)
- The boot checks every schedule (the definition, the zone, the args, the policies) and, with
  `database.runtime_role` in the config, requires a scheduled type declared `unscoped`. (R20)
- `ctx.schedule()` and `ctx.scheduled_for()` in a job, and in `JobInfo`. (R20)
- `rwfw schedule list|show|run|pause|resume|forget`, run in the app's binary as `__rwfw schedule:*`.
  (R20)
- The `schedule` config section: `timezone`, `enabled` and `disabled` (names an environment registers but
  never runs). (R20)
- The watcher's alarms for a schedule that is late (`error`) or enqueues nothing (`warn`), and
  `"scheduler": "running" | "failing" | "off"` in `/health`. (R20)
- Tests: `app.schedule()` with `run_due()`, `travel_to_next(name)`, `fire(name)`, `upcoming(name, n)` and
  the asserts of what fired. (R20)
- The `rwfw-schedule` skill and `rwfw docs schedule`. (R20)

### Changed

- The core migration `202612120001_create_rwfw_schedules` makes `rwfw_schedules` and adds `schedule`,
  `scheduled_for` and `retry_wait` to `rwfw_jobs`. Every enqueue writes `schedule` and `scheduled_for`, so
  until the migration runs every enqueue fails and a worker refuses to start: migrate before this version
  serves (UPGRADING, corrected on 2026-12-13). (R20)
- The worker's control pool has 3 connections on Postgres when the app declares schedules. (R20)
- `rwfw new module` writes `src/schedule.rs` and wires it in `Module::schedule`. (R20)
- The dogfood app deletes expired sign-in sessions and OAuth states every hour, with a schedule. (R20)

## 0.1.0-alpha.20 (2026-12-11)

### Added

- The job queue, `rwfw_core::jobs` and `state.jobs` ([docs/JOBS.md](docs/JOBS.md)). A job is a type of
  its args with `#[job(name = "..", ..)]` on its `impl Job`; `enqueue_in(&conn, job)` puts it in the
  caller's transaction, so a rollback leaves no job, and the worker runs it at least once, with the scope
  (tenant, user, values) that enqueued it. `run` returns `Ok`, an error (retried with exponential backoff
  and jitter), `JobError::retry_in`, `fatal`, `snooze` or `cancel`; a panic and a timeout are errors.
  What the job writes through `ctx.db()` commits with its completion. `on_dead` runs as a job of its own
  when a job dies. `ctx.get::<T>()` and `state.get::<T>()` reach the services given with
  `RwfwApp::provide`. `ctx.spawn_blocking` holds the slot and the lease. (R19)
- Dedupe by `(name, tenant, key)`: `unique = "pending"` or `"active"`, `debounce` with `max_wait`,
  `throttle` (merging or `throttle_drop`), and `after_dead` to hold a key after a dead job. Also
  `priority`, `attempts`, `timeout`, `expire_after`, `sensitive` (args out of logs and out of the row
  when it ends), `unscoped` and `max_snoozes`. (R19)
- The worker: a supervisor per process, a loop per queue with its own concurrency, claims through a
  partial index with `FOR UPDATE SKIP LOCKED`, woken by the bus (`rwfw.jobs`, sent in the enqueuing
  transaction) and by a poll. Leases renewed by a heartbeat on a connection of its own; every transition
  fenced by the run; a lapsed lease rescued by the reaper, three losses and the job is
  `dead(lost_too_often)`. On Postgres and on SQLite. (R19)
- The table `rwfw_jobs`, with `rwfw_job_queues` and `rwfw_job_throttles`, from the core migration
  `202612110001_create_rwfw_jobs`. The maintenance expires, purges by retention, and handles names no
  binary knows. The watcher, in every process with jobs, samples each queue: the brake past
  `jobs.max_backlog`, warnings past `backlog_warn` and on steady growth, an error for a queue no worker
  serves, the notification queue's breaker and the dead tuples of the table. (R19)
- `rwfw_core::process::run(Entry::new(build_app).migrations(..).modules(..).commands(..))`, which owns
  `main`: the roles `web`, `worker` and `all` (the argument, then the config's `role`, then `all`),
  `__rwfw` commands, the app's own commands, HTTP with `ConnectInfo<SocketAddr>`, and a graceful shutdown
  on SIGTERM and Ctrl-C that gives the running jobs back. `process::serve(app, role)` for a `main` of its
  own. `RwfwApp::build_app()` returns `App` (`map_router`, `state`, `into_parts`, `into_router`), and
  `RwfwApp::on_worker(..)` runs when the worker starts. (R19)
- `jobs::Worker::start(state)` and its `WorkerHandle` (`shutdown(deadline)`, `is_idle`). (R19)
- `rwfw jobs status|list|show|retry|cancel|pause|resume|purge`, run in the app's binary as
  `__rwfw jobs:*`. (R19)
- `/health` says the role and the worker: `{"role": "all", "jobs": {"worker": "running", "running": 0}}`.
  (R19)
- Tests: `app.jobs()` with `run_due()`, `drain()`, `perform(job).attempt(n)`, `maintain()`,
  `watch_once()`, `start_worker()`, `wait_idle()` and the `assert_enqueued*` asserts;
  `TestApp::builder().provide(..)` swaps a service for a fake. (R19)
- `rwfw_tauri::serve_app_in_background_with` and `desktop::attach_app(app, config, build_app)`, which
  run the worker; closing the window gives the running jobs 2 s. (R19)
- The `rwfw-jobs` skill and `rwfw docs jobs`. (R19)

### Changed

- `Scope::begin` returns a `ScopedTransaction`, which derefs to the `DatabaseTransaction`. (R19)
- `RwfwApp::build()` and `App::into_router()` refuse when jobs are registered and the role is not `web`,
  outside the test config: nothing could run them. (R19)
- `rwfw dev` starts the app in a process group of its own, stops it with SIGTERM before it kills, and
  passes `RWFW__JOBS__SHUTDOWN_SECS=2`. (R19)
- `rwfw new app` generates a `main.rs` on `process::run`, a `build_app` in `lib.rs`, an entrypoint that
  passes its arguments (`exec rwfw-app "$@"`) and `ENV RWFW__JOBS__APP_NAME` in the Dockerfile; the
  desktop shell calls `attach_app`. (R19)

### Removed

- `AppState.broadcaster`, deprecated in 0.1.0-alpha.19. (R19)

## 0.1.0-alpha.19 (2026-12-10)

### Added

- `state.bus` and `rwfw_core::bus`: an app's instances tell each other that something changed.
  `Message::new(channel, id)`, with `.with_origin(..)`; `bus.publish_in(&conn, message)` in a
  transaction (the `ScopedDb`, a `Scope::begin` transaction, any transaction of the app's database),
  `bus.publish(message)` on its own; `bus.subscribe(channels)`, a `Subscription` of `Delivery::Message`
  or `Delivery::Gap` that leaves the bus when dropped; `bus.close()`. A channel is ASCII letters,
  digits, `.`, `_`, `:` and `-`, 1 to 200 bytes, and `rwfw.bus.*` is the bus's own; the id is up to 200
  bytes with no control character; the origin is `[A-Za-z0-9_-]`, 1 to 64 bytes. A bad value is a
  `BusError` before any SQL, and `?` turns a `BusError` into an `AppError`. A subscription holds
  `bus.buffer` messages and then gets a gap. On SQLite the bus is in memory and delivers at the publish,
  in the process. (R18)
- The Postgres driver: one LISTEN per app on `bus.channel`, the channel and the id in a JSON payload
  (`c`, `i`, `o`) that a trigger can send too. `publish_in` runs `SELECT pg_notify($1, $2)` in the
  caller's transaction, so the message goes out at the commit and not at all on a rollback, and the
  app's own instance hears it back after the commit. The listener opens on the first subscription, in a
  pool of its own of one connection with the options of the app's pool, the runtime role included
  (`application_name=rwfw_bus`). A ping through the app's pool every `bus.heartbeat_secs` proves the way
  from publish to listener; a ping that does not come back rebuilds the listener, waiting 1 s to 30 s
  between tries, and each return to listening is a gap for every subscription. A new listener that
  never hears its own ping logs an `error` about transaction-mode poolers and tries again every 10
  minutes. A `warn` when the server's notification queue is over half full. (R18)
- The `bus:` config section, all optional: `driver` (`auto`, `postgres` or `memory`), `channel`
  (`rwfw_bus`), `listen_url`, `heartbeat_secs` (30), `buffer` (256) and `refresh_jitter_ms` (5000).
  `AppConfig::bus()` returns an error for a section that does not read. The boot refuses `memory` on
  Postgres, `postgres` on SQLite, a channel that is not `[a-z0-9_]` up to 63 bytes, a zero
  `heartbeat_secs` or `buffer`, a `listen_url` without Postgres, and a `listen_url` that fails its probe:
  a LISTEN there that hears, within 5 s, a value published through `database.url`. (R18)
- `app.bus()` in tests gives a `TestBus`, which records what the app's bus delivers from then on:
  `wait_for(channel)`, `assert_delivered`, `assert_not_delivered`, `settle()` (everything committed so
  far has arrived), `gap()`, `delivered()` and `app_bus()`. `app.another_instance(build_router)` boots a
  second instance of the app on the same database, sharing the clock and the factories' sequences; the
  database goes with the last instance. The test app sets `bus.refresh_jitter_ms` to 0 and closes the bus
  before it drops the database. (R18)
- `rwfw_core::view::turbo::refresh()`, `<turbo-stream action="refresh"></turbo-stream>`, and
  `state.bus.refresh_delay()`, the random wait before the refresh of a gap or a reconnection. (R18)
- The guide `docs/BUS.md` (`rwfw docs bus`); FRONTEND ("Real-time"), TESTING ("The bus"), ARCHITECTURE,
  MODULES and the `rwfw-frontend` and `rwfw-testing` skills point to it. (R18)

### Changed

- `TurboStream::render` escapes `target` and `method` (`&`, `"`, `'`, `<` and `>`). The HTML inside the
  `<template>` goes in as it is. (R18)
- The blog's live list runs on the bus. `POST /blog/posts` publishes the new post's id on `blog.posts`
  and logs a failure to publish. `GET /blog/posts/stream` subscribes before it answers, opens with an
  `rwfw-open` event that has an id, renders each post's card on the connection of whoever watches, skips
  an id that is not a post's, and sends a refresh on a reconnection (`Last-Event-ID`), on a `?total=`
  other than the current count and on a gap. A post created on one instance reaches the pages open on
  the others. (R18)
- When the commit of a request's transaction fails because Postgres's notification queue is full, the
  log gets an `error` (target `rwfw::bus`) that says which session to look for. The answer is still a
  500. (R18)

### Deprecated

- `AppState.broadcaster`, the broadcast of HTML within one process. It works as before, with a
  deprecation warning pointing to `state.bus`, and goes away in 0.1.0-alpha.20. The steps are in
  [UPGRADING.md](UPGRADING.md). (R18)

## 0.1.0-alpha.18 (2026-12-10)

### Added

- `database.runtime_role`: on Postgres the app's connections act as this role, which owns nothing, so
  row-level security applies to them (a superuser ignores it). The migrations and `rwfw migrate`
  stay the login. At boot, on `rwfw migrate` and in the test harness, the login makes the role when it
  may (`NOLOGIN NOINHERIT`), checks it may act as it, and grants it the rows of every table and the
  sequences, also of later tables (`ALTER DEFAULT PRIVILEGES`); when it may not, it stops with the SQL a
  database admin runs. `rwfw new` writes `runtime_role: <database>_runtime` for a Postgres app. (R17)
- A core migration with `rwfw_protect(table, column)` (row-level security on, the policy
  `rwfw_tenant` with the cast on the function's side so the index serves, and `rwfw_unscoped`),
  `rwfw_enable(table)` for a policy of the app's own, `rwfw_unprotect(table)` for a down, and
  `rwfw_tenant_id()`, `rwfw_user_id()` and `rwfw_setting('app.x')` for policies. In `public`, with
  the `rwfw_` prefix. SQLite gets none of them. (R17)
- `rwfw_core::scope::Scope`: a tenant, a user and keys of the app (`set("app.x", ..)`), as settings
  local to a transaction; `scope.begin(&db)` opens one with it. `Scope::unscoped("reason")` crosses
  tenants, as the role `<login>_unscoped` that the policy `rwfw_unscoped` lets see every row, and logs
  the reason. (R17)
- `RwfwApp::scope(resolver)`: `scope::from_path::<T>(name).check(f)` and `from_header` (a claimed
  tenant without `.check` does not compile; a failed check is a 404), `scope::from_user(f)`, or the app's
  own `ScopeResolver`. Without one, the scope is the signed-in user. (R17)
- The `ScopedDb` extractor: the request's transaction with its scope, on a pool of its own
  (`database.scope_connections`). It commits when the handler returns `Ok`, also with a 4xx, and rolls
  back on `Err(AppError)`, a 5xx or a panic; a failed commit is a 500. `db.commit()`/`db.rollback()` in
  the middle, `db.begin()` as a savepoint, `db.scope()`. The `Scope` extractor, and `Authorize::db()` and
  `Authorize::header()` for rules and resolvers. On SQLite there is no transaction per request. (R17)
- At boot, on Postgres, once a table has row-level security or a policy, `build` refuses an app whose
  role is a superuser, has `BYPASSRLS`, inherits the unscoped role or owns a protected table, a table
  with policies and row-level security off, and a view that reads a protected table as its owner. (R17)
- `rwfw_core::testing::assert_tenant_tables_protected(db, columns, exceptions)` fails for a table with a
  tenant's column and no row-level security or no policy, and for a materialized view over a protected
  table; each exception needs a reason. (R17)
- The guide `docs/TENANCY.md` (`rwfw docs tenancy`); MODULES, TESTING and the `rwfw-module` and
  `rwfw-scaffold` skills point to it. (R17)

### Changed

- A write that row-level security refuses is a 404 (`AppError::NotFound`), with a `warn` naming the
  table and which parts of the scope were set; "permission denied for table" is a 500 that says the
  runtime role lacks a grant. (R17)
- `TestApp::builder().config("database.max_connections", n)` now wins over the harness's default of 4.
  (R17)

## 0.1.0-alpha.17 (2026-12-10)

### Added

- `sql!("SELECT .. WHERE id = {id}")` writes raw SQL with the variables it names sent as bind
  parameters, numbered for the backend when it runs (`$N` on Postgres, `?` on SQLite). `{a.b}` takes a
  field, `{x:raw}` puts a `&'static str` in the text (a `String` does not compile), a `Sql` in the braces
  goes in with its parameters, `{ids:list}` sends one parameter per item (an empty `IN` matches nothing,
  an empty `NOT IN` fails), and `{{`/`}}` are braces. A bad string fails when the code compiles, and so does
  a `$1` in it. In `rwfw_core::prelude` too. (R16)
- `rwfw_core::sql::Sql`, what `sql!` builds: `push`, `Sql::join(parts, separator)`, `Sql::time(at)` and
  `Sql::now()` for a timestamp column (a `timestamptz` on Postgres, the framework's text on SQLite);
  `.execute`, `.all`, `.optional`, `.one` and `.all_as`/`.optional_as`/`.one_as` for a
  `FromQueryResult`, on a connection or a transaction; `.statement(backend)`. Its `Debug` and the error of
  `.one` show the SQL and the number of parameters, never the values. (R16)
- `rwfw_core::testing::assert_sql_is_bound(root)` fails, with file and line, where the code of a `src/`
  folder builds SQL with `format!` and a value or calls an `escape_sql`; a `// rwfw: raw sql: <reason>`
  comment lets one statement through. `rwfw new` writes `crates/app/tests/sql_guard.rs`, which runs it on
  the app, and RWFW runs it on its own workspace. (R16)
- `AppError: From<DbErr>`, so `?` on a database error in a handler is a 500. (R16)
- The guide `docs/SQL.md` (`rwfw docs sql`), with the before and after of each raw SQL pattern found in
  the apps; the agent block and the `rwfw-module` and `rwfw-scaffold` skills point to it. (R16)

### Changed

- RWFW's own raw SQL goes through `sql!`: sessions, roles and permissions, flash, the migration ledger and
  lock, the SQLite pragmas, the test harness, factories and test databases. Times that were literals in the
  text are parameters now. Only the migration files and the Postgres DDL of test databases stay as text,
  marked. (R16)
- `rwfw-core` always depends on `rwfw-macros`, which it took only with `testing` before. (R16)

### Removed

- `rwfw_core::query` (`SqlQuery`, `render_template`, `SqlValue`, `SearchColumn`, the search operators,
  the filter, the paginator, `QueryParams`, `ListOfRecords`, `PaginationMeta`), which put values in the
  SQL text and which nothing ran, and the `queries` modules of `mod-auth` and `mod-blog`. The crate-private
  `escape_sql` went too. `rwfw_core::pagination` stays. (R16)

## 0.1.0-alpha.16 (2026-12-09)

### Added

- A migration can carry the SQL that undoes it: `.down(sql)`, and `.down_sqlite(sql)` when SQLite needs
  another, in `<version>_<name>.down.sql` files. The checksum covers the up only, so a down can be added to
  a migration that ran. (R15)
- `rwfw migrate rollback` undoes the last batch (what the last `rwfw migrate` applied), or the last N
  migrations with `--step N`, newest first. It checks them all first and refuses, undoing nothing, when one
  has no down or is no longer in the code. With `env: production` it only lists them unless `--force`.
  (R15)
- `rwfw migrate status` lists each migration as `applied`, `pending`, `changed` (ran with another up) or
  `missing` (in the ledger, not in the code), with its batch and whether it has a down; it fails on a
  `changed` one. `rwfw_core::migration::status`, `rollback` and `plan_rollback` are the same as API, and
  `status` only reads, for a readiness check. (R15)
- `rwfw generate migration <name> --module <module>` writes an empty migration, its SQLite twin and its
  down, and the entry in the module's list. `rwfw generate model` and `scaffold` write the down of the
  table (`DROP TABLE IF EXISTS`), and `rwfw new` copies the template `migration.down.sql.tera`. (R15)
- `rwfw_core::command::run` runs the `__rwfw` commands of the app's binary (`migrate`, `migrate:status`,
  `migrate:rollback`); the `main.rs` that `rwfw new` writes hands them to it. (R15)
- `Migration::without_transaction()` for what Postgres refuses in a transaction. (R15)

### Changed

- Each migration, and each down, runs in a transaction with its ledger row: one that fails leaves nothing
  behind, also on SQLite, where each statement used to commit on its own. On Postgres it takes an advisory
  lock first, so replicas that boot together and all migrate apply each migration once. (R15)
- The ledger gains `batch` and `seq`, added to an existing one; both accept null, so an image with an
  older RWFW keeps writing to it, and its rows count as batch 1. (R15)
- The checksum of a migration comes from the `siphasher` crate, with the algorithm and values
  `DefaultHasher` gave, which Rust does not promise to keep. (R15)
- Generated migration versions are the UTC date and time (`20261209153000`) instead of seconds since
  1970. (R15)
- The `blog` module's migrations have downs. (R15)

## 0.1.0-alpha.15 (2026-12-09)

### Added

- `#[derive(Factory)]`, from `rwfw_core::testing` with the `testing` feature, writes the rows a test
  needs. The struct names a SeaORM entity (`model = Post`) or a table (`table = "billing.accounts"`, with
  `returns = T` to read the row as a type); each field is a column, with `default = expr`, `fake`,
  `fake = expr` or `belongs_to = Factory`. The builder has a setter per field, `state`, `sequence`,
  `for_<parent>`, `create`, `create_many` and `make`; `n` numbers the rows of each factory in a test, and
  `timestamps` takes the test's clock. The guide is the "Factories" section of `rwfw docs testing`.
  (R14a)
- `rwfw_core::testing::UserFactory` writes a user to `auth_users` with a known password, and gives it
  roles (`role`, `admin`) and permissions (`permission`). It returns a `TestUser`. (R14a)
- Sample data comes from the `fake` crate, reexported as `rwfw_core::testing::fake`, with a seed per test
  app. The test prints it, `RWFW_TEST_SEED` repeats it, and `TestApp::builder().seed(n)` fixes it.
  (R14a)
- `rwfw generate model` and `rwfw generate scaffold` write the model's factory in the module's
  `src/factories/`, behind a `testing` feature of the module, and turn the feature on in the
  dev-dependencies of `crates/app`. The scaffold also writes a test of its pages and forms in
  `crates/app/tests/<module>_<resource>.rs`. `rwfw new` copies the new templates (`factory.rs.tera`,
  `test.rs.tera`, `migration.sqlite.sql.tera`) to `.rwfw/templates`. (R14a)

### Changed

- The generated table is `<module>_<resource>` (`blog_products`), without a schema, as `docs/MODULES.md`
  asks, and the migration comes with its SQLite twin, so a scaffold works on SQLite. The `table` of the
  templates is still the name in URLs and permissions; `table_name` is the table. A project whose own
  `migration.sql.tera` has no `migration.sqlite.sql.tera` gets the Postgres file only, with a warning.
  (R14a)
- The `blog` module has a `PostFactory`, and the tests of `rwfw-app` create their posts and users with
  factories. (R14a)

## 0.1.0-alpha.14 (2026-12-09)

0.1.0-alpha.13 has a git tag but was not published to crates.io: its changes, below, ship in this
release.

### Fixed

- Each checkout of an app (a git worktree) gets a test template of its own on Postgres: the folder of
  the package under test is part of its name. Two worktrees with different migrations testing at once
  on one server shared the template, and the one without a migration rebuilt it while the other cloned
  it. The harness drops the templates no test process used for a week; the last use is in the comment
  of the template. (R14)

## 0.1.0-alpha.13 (2026-12-08, not published to crates.io)

### Added

- `rwfw_core::testing`, behind the new `testing` feature, tests an app in memory. `TestApp` builds it
  with a database of its own and a clock of its own, sends requests through every layer (cookies kept in
  a jar, the CSRF token sent for each form), signs in (`sign_in`, `sign_in_admin`, `sign_out`) and checks
  the answers: status, redirect, text, CSS selectors, turbo-streams, form errors, flash, JSON and rows of
  the database. `app.serve()` and `testing::serve(router)` serve on a real port for what needs TCP. The
  guide is `rwfw docs testing`. (R14)
- `#[rwfw_macros::test]` turns an `async fn` into a test. With `app: TestApp` it builds the app from the
  package's `build_router` and `run_migrations`, or from `app = path::to::factory`; `flavor =
  "multi_thread"` picks the runtime. (R14)
- Each test gets a database of its own: on Postgres, a clone (`CREATE DATABASE … TEMPLATE`) of a template
  migrated once per process and rebuilt when the migrations change; on SQLite, a copy of a template file.
  It is dropped at the end, even when the test panics. `RWFW_TEST_DATABASE_URL` picks the server and
  `RWFW_TEST_KEEP_DB=1` keeps the database. On Postgres the test user needs `CREATEDB`. (R14)
- `rwfw_core::clock`: `clock::now()` is the system time outside a test and the test app's clock inside
  one, which `app.travel`, `travel_to`, `freeze` and `travel_back` move. Sessions, the flash, `/health`
  and the code `rwfw new` and `rwfw generate scaffold` write read it. `AppState` has the app's `clock`.
  (R14)
- `rwfw new` writes `config/test.yaml`, puts `rwfw-core` with `testing` in the dev-dependencies of
  `crates/app`, and ships `tests/home.rs` and tests of its example. The agent files gain the
  `rwfw-testing` skill. (R14)
- `database.max_connections`, optional: the size of the Postgres pool (16 when absent). (R14)

### Changed

- The `env` key of the configuration, when present, wins over `RWFW_ENV` for `AppConfig::env()`,
  `is_development()` and `is_test()`. A test app has `env: test`, so it starts no livereload watcher.
  (R14)
- `mod-blog` and `mod-auth` read the time with `rwfw_core::clock::now()`. (R14)
- The tests of `rwfw-app` and `rwfw-core` run on the harness, on SQLite by default and on Postgres with
  `RWFW_TEST_DATABASE_URL`; the smoke runs the tests of a generated app on Postgres and on SQLite. (R14)

### Fixed

- `rwfw new module` and `rwfw generate scaffold` add a dependency to the `[dependencies]` table of the
  manifest instead of its end, where a `[dev-dependencies]` table would take it. (R14)
- `mod-auth`'s `RegisterUserUseCase` checks the sign-up rules again (name, email, a password of 8 or more
  characters, the confirmation), as it did up to 0.1.0-alpha.11. In 0.1.0-alpha.12 only the
  `/auth/register` route checked them, so code that called the use case directly, such as a seed or an
  admin screen, created users with any password.

## 0.1.0-alpha.12 (2026-12-08)

### Added

- Live validation: a form with `data-controller="precognition"` validates each field as the user leaves
  it, without a reload, and shows or clears its error. The route's `#[input]` authorizes, reads,
  validates and checks as on submit, answers in Laravel's Precognition protocol (`204` with
  `Precognition-Success: true`, or `422` with the errors of the fields in `Precognition-Validate-Only`),
  and the handler does not run. A page with its own JavaScript can use the protocol without the
  controller. The controller is `web/assets/precognition.js`, registered in `boot.js`; `rwfw new` ships
  it. (R13)
- `#[rwfw_macros::input(check = path::to::fn)]`: an
  `async fn(&Input, &mut Authorize<'_>) -> Result<(), AppError>` for the rules `validator` cannot see,
  such as a value already in the database. It runs after the validation, on submit and live, and its
  errors join the validation's. `Input::check` and `Authorize::validates(field)` are new in
  `rwfw_core::input`. (R13)
- `rwfw_core::precognition`: the layer that keeps the body of a precognitive request for `#[input]` alone,
  so axum's `Form<T>` and `Json<T>` refuse it with 415 before their handler runs; a route that does not
  answer as precognitive is logged. (R13)

### Changed

- `<x-field>` always renders the place of its error (`data-precognition-error-for`, hidden when empty),
  and its input carries `aria-describedby`, `aria-invalid` when it has an error, and the border classes of
  both states in `data-invalid-class` and `data-valid-class`. (R13)
- `mod-blog`'s create and edit forms, `mod-auth`'s sign-up form and the form of `rwfw generate scaffold`
  validate live. The sign-up checks "Email already taken" and "Passwords do not match" in its input
  (`check` and `must_match`), so they show as the user leaves the field; the use case keeps the email
  check for two sign-ups at once. (R13)
- A request with `Precognition: true` does not read or write the `rwfw_flash` row. (R13)

## 0.1.0-alpha.11 (2026-12-08)

### Added

- `#[rwfw_macros::input(authorize = ..)]` on a struct makes it an extractor that authorizes the request
  before reading the body, reads a form or JSON body and validates it (`validator`), so the handler gets
  only input that is allowed and valid. `authorize` is required, and the struct does not compile without
  it: `anyone`, `authenticated`, `can("permission")`, or the path of an
  `async fn(&mut Authorize<'_>) -> Result<bool, AppError>`. A form fills a `Vec<T>` from a repeated field,
  an empty value of an `Option<T>` field is `None`, and a value that does not fit is an error of its field.
  `rwfw_core::input` holds the `Input` trait, `Authorize` and the rules. (R12)
- A form posted from a page whose answer is `AppError::Validation` goes back to that page with
  `303 See Other`, and the page gets the `errors` and `old` shared props. The page is the form's `_back`
  field, the `Referer` of the same origin, or `/`. A JSON body, `Accept: application/json` and `/api/*`
  keep the 422 JSON. (R12)
- Shared prop `old`: the fields of the form that failed, as sent. It leaves out `_csrf`, `_method`,
  `_back`, any name with `password` and the names in the new `forms.secret_fields` setting, and holds at
  most 64 KB. (R12)
- `rwfw_flash` table, created by a migration of the core (module `rwfw`) that runs before the modules'
  migrations. (R12)
- `rwfw_core::validation::not_blank`, a `validator` rule for a required text field. (R12)

### Changed

- The flash of `with_success`, `with_error` and `with_info` goes in the `rwfw_flash` table with the
  `errors` and `old` of a failed form. The `rwfw_flash` cookie carries only a random token (HttpOnly,
  SameSite=Lax, 5 minutes), whose SHA-256 the table keeps; it used to carry the message in hex for 60 s.
  The next page reads the row once, and a prefetch does not read it. (R12)
- `mod-blog` creates and updates posts, and `mod-auth` signs in and registers, through `#[input]`. A wrong
  password or a taken email goes back to the form with the email filled in and the password empty. (R12)
- The login and sign-up forms post with `data-turbo="false"`: their pages reload on a Turbo visit, so
  Turbo would read the errors of a failed submit and then show the page without them. (R12)
- `rwfw generate scaffold` and the `blog` and `shop` examples of `rwfw new` generate `#[input]` inputs and
  handlers that return `AppError::Validation` instead of rendering the form again with 422. The scaffold
  adds `validator` to the module's `Cargo.toml`. The `.rwfw/templates` that `rwfw new` writes are now the
  same as the built-in templates. (R12)

### Fixed

- `POST /blog/posts` did not check `blog.posts.create`: any signed-in user could create a post. (R12)

### Removed

- The shared props no longer read the `rwfw_errors` cookie, which nothing wrote. (R12)

## 0.1.0-alpha.10 (2026-12-08)

### Added

- Turbo Frame requests get only the template block named like the frame (`Turbo-Frame: results` →
  `{% block results %}`) when the block holds `<turbo-frame id="results">` and appears verbatim in the
  rendered page; otherwise the full page, as before. (R03)
- `View::fragment("block")` renders one block of a template as it appears in the page, for `render`,
  `render_status` and `render_fragment`. `View::turbo_frame()` returns the `Turbo-Frame` header, and
  `rwfw_core::view::TURBO_FRAME` names it. (R03)
- Demo page `/demo/frames`. (R03)
- `rwfw_core::view::no_prefetch` middleware: a prefetch (Turbo's `X-Sec-Purpose: prefetch`, the browser's
  `Sec-Purpose: prefetch`) gets `204 No Content` with `Cache-Control: no-store`, and the handler does not
  run; on the click Turbo reloads the URL. `is_prefetch`, `X_SEC_PURPOSE` and `SEC_PURPOSE` come with it.
  (R04)
- `rwfw_core::view::sensitive` middleware: `Cache-Control: no-store` on every response of the route or
  module, and `sensitive: true` in the template, which the base layout turns into
  `<meta name="turbo-cache-control" content="no-cache">`. (R04)
- `layouts/base.html.j2`: `turbo-refresh-method=morph` and `turbo-refresh-scroll=preserve` (blocks
  `turbo_refresh_method` and `turbo_refresh_scroll`), `turbo-prefetch` (block `turbo_prefetch`), and an
  empty `head` block. (R04)
- Demo pages `/demo/refresh` (morph on a form that redirects back) and `/demo/report` (`no_prefetch`). (R04)
- Page metadata in `layouts/base.html.j2`: blocks `title`, `description`, `image`, `og_type`, `canonical`
  and `robots` become `<title>Page · App</title>`, `<meta name="description">`, `og:*`, `twitter:card`,
  `<link rel="canonical">` and `<meta name="robots">`. An app sets defaults in its own base layout; a page
  replaces them or extends them with `{{ super() }}`. (R05)
- Template filters `striptags` and `truncate`, with Jinja2's semantics. (R05)
- `app.url` in the config (`RWFW__APP__URL`), the app's public URL, reaches templates as `app_url`; the
  layout makes `image` and `canonical` paths absolute with it. Generated apps set it in
  `config/development.yaml`. (R05)
- The blog post page fills `title`, `description`, `og_type` and `canonical`. (R05)
- `rwfw_core::method_override`: a form-encoded POST with `_method=put`, `patch` or `delete` reaches the
  route's handler for that method. It runs before routing and only on paths the CSRF check covers.
  `RwfwApp::build()` installs it. (R06)
- `RwfwApp::fallback(handler)`: the app's 404 page, run inside the CSRF, shared-props and security-header
  layers. (R06)
- `route('/blog/posts/{id}', id=post.id)` in templates and `rwfw_macros::route!("/blog/posts/{id}", id = ..)`
  in Rust build an internal URL from the route's full path: parameters fill the path, other names become
  the query string, values are percent-encoded. `route!` checks its parameters at compile time. (R07)
- `RwfwApp::build()` builds the app's route table and checks, before it returns, every `route!` in the
  binary and every `route('…')` with a literal path in the templates: a link to no route stops the boot,
  with the file, the line and a suggestion. (R07)
- `rwfw_core::routes`: `RouteTable`, `Pattern`, and `declare`, which puts a hand-written route in the
  table (`.route(declare("/counter"), get(counter))`). `RwfwApp::declare_route` does the same for a route
  the app mounts after `build()`. `ViewRenderer::layered_for_app` and `ViewRenderer::routes`. (R07, R09)
- `<x-lazy id src>`: a `<turbo-frame loading="lazy">` that loads a slow part of the page from its own
  route, with the body as skeleton and an `error` slot shown when the load fails. `<x-poll id src every
  until>`: a frame that reloads from `src` while the tab is visible, one request at a time, waiting longer
  after failures, and stops when the server renders it with `until`. Both ship in `rwfw new app` with
  their Stimulus controllers, `web/assets/lazy.js` and `web/assets/poll.js`, registered in `boot.js`.
  (R08)
- Template filter `duration_ms`: `"10s" | duration_ms` gives `10000`; a value without a unit, or below
  `min=`, is a template error. (R08)
- Templates see the request's `Turbo-Frame` header as `turbo_frame`. (R08)
- Demo pages `/demo/lazy` and `/demo/poll`. (R08)
- `asset('app.css')` in templates gives `/assets/app.css?v=<hash>`, the first 16 hex digits of the SHA-256
  of the file `/assets/app.css` serves. A file that is not there is a template error, and
  `RwfwApp::build()` checks every `asset('…')` with a literal path, with the file, the line and a
  suggestion. (R09)
- `/assets` and `/vendor` answer with a strong `ETag` and a `304` to a matching `If-None-Match`. An
  `/assets` URL whose `v` is the file's version is cached with `public, max-age=31536000, immutable`; any
  other request gets `no-cache`. `rwfw_core::assets::AssetStore` finds the file for the handlers,
  `asset()` and the boot check, and `AppState::assets` holds it. (R09)
- `rwfw vendor add <package>[@<version>]` vendors jsDelivr's ESM build of an npm package and the builds it
  imports into `web/vendor`, as `<package>@<version>.js` with each import pointing at the local copy, and
  pins each file in `vendor.lock` with the SHA-384 of that copy. `--file <path>` takes one file of the
  package byte for byte. On a package the lock has, `add` upgrades it, deletes the files nothing imports
  any more, and replaces the old path and integrity in the app's and modules' templates and `web/assets`
  scripts. `rwfw vendor remove <package>` takes a package and its unused dependencies out. (R10)
- `rwfw vendor verify` checks, without network, that each vendored file matches its lock entry and that
  every `integrity` the templates give a vendored file is the lock's; `--remote` also compares the package
  files with jsDelivr. (R10)
- `vendor.lock` entries can have `requires`, the entries the file imports, and `dependency = true`, for
  an entry that came in with another package. (R10)
- `{{ importmap(preload=[…]) }}` in templates writes the page's import map, built from `web/vendor.lock`
  and the JS files of `web/assets`: each JS file maps to its URL with `?v=`, each package the app vendored
  gets its name (`import { Chart } from "chart.js"`), the lock's SHA-384 goes under `integrity`, and each
  name of `preload` gets a `modulepreload`. The map has `data-turbo-track="reload"`. (R11)
- When a template calls `importmap()`, the `script-src` of each HTML response gets the map's sha256 hash,
  so the map runs under a CSP without `'unsafe-inline'`. A policy that allows inline scripts stays as
  configured, and a handler that sets its own CSP keeps it. (R11)
- A `/vendor` URL whose `v` is the file's version is cached with `public, max-age=31536000, immutable`,
  like `/assets`. (R11)
- When a template calls `importmap()`, `RwfwApp::build()` checks that `vendor.lock` reads and that
  `/vendor` serves each JS file it names. (R11)
- `AssetStore::import_map()` gives the map of the files served now, with its text, its CSP hash and
  `ImportMap::add_to_csp`; `rwfw_core::assets::csp_with_source` adds a hash to a policy by the same
  rules. `rwfw_core::assets::lock` reads `vendor.lock`. `AssetEmbed::with_vendor_lock` and
  `with_asset_list` let a binary without `web/` build the same map. (R11)
- `rwfw vendor add` keeps one copy of each module: an import between vendored files moves to the newest
  copy of the same module that the importer's `package.json` range accepts (`dependencies`,
  `peerDependencies`, `optionalDependencies`), as npm does in `node_modules`, and the copies nobody
  imports are not written. A Stimulus component from npm imports the app's `vendor/stimulus.min.js`. When
  two copies stay, the warning says which range or request keeps them. (R11a)
- An upgrade of a package that another vendored package imports moves that import to the new version when
  its range takes it, and keeps the old version for it otherwise. Under a fixed name (`turbo.min.js`,
  `stimulus.min.js`), an upgrade outside an importer's range changes nothing. (R11a)
- `rwfw vendor verify` fails when a vendored ESM build imports a `/vendor/` file the lock does not have.
  (R11a)

### Changed

- Responses from `View::render` and `View::render_status` carry `Vary: Turbo-Frame`. (R03)
- The logout form of `layouts/app.html.j2` and the SSO buttons of the login template use
  `data-turbo="false"`: a normal browser navigation, which can follow a redirect to the identity provider
  and drops Turbo's in-memory caches. `POST /auth/logout` answers with `Cache-Control: no-store`. (R04)
- `GET /auth/sso/{provider}/start` is behind `no_prefetch`. (R04)
- `layouts/auth.html.j2` sets `turbo-visit-control=reload`: a Turbo visit or frame request that ends on
  the login page becomes a full page load. (R04)
- A page's title carries the app's name: `Sign In · RWFW` instead of `Sign In`. The home page shows the
  app's name alone. (R05)
- The generated `config/production.yaml` has an `app:` section with the app's title and a commented
  `url`; before, a generated app was called "RWFW" in production. (R05)
- The router `RwfwApp::build()` returns has the app as its fallback, so `method_override` runs before
  routing. Routes, merges and layers added to it work as before; a `.fallback(..)` on it now replaces the
  whole app (use `RwfwApp::fallback`), and merging a router that has a fallback panics. (R06)
- The blog updates with `PUT /blog/posts/{id}` and deletes with a form that posts `_method=delete`;
  `POST /blog/posts/{id}/edit` is gone. `rwfw generate scaffold` and the `blog` and `shop` examples of
  `rwfw new` generate update and delete the same way. (R06)
- `mod-blog`, `mod-auth` and the demo module link and redirect with `route()` and `route!`, and so do
  `rwfw generate scaffold` and the `blog` and `shop` examples of `rwfw new`. The `rwfw_routes` macro
  declares every file route. (R07)
- The base layout of `rwfw-app` and of `rwfw new app` links `app.css`, `boot.js` and `dev-livereload.js`
  with `asset()`, and marks them `data-turbo-track="reload"`: after a deploy changes one of them, the next
  Turbo visit loads the whole page. (R09)
- In production `/assets` and `/vendor` used to answer without `Cache-Control` or a validator, so the
  browser downloaded every file again on each full page load; they now send `no-cache` with an `ETag`.
  (R09)
- The `vendor.lock` header of `rwfw-app` and of `rwfw new app` names `rwfw vendor add`, `remove` and
  `verify`; it used to name `rwfw add component`, which never existed. (R10)
- The base layout of `rwfw-app` and of `rwfw new app` calls
  `{{ importmap(preload=["@hotwired/turbo", "@hotwired/stimulus"]) }}` before `{% block head %}`, instead
  of two `modulepreload` links with the integrity written by hand. Turbo, Stimulus and the controllers
  load with `?v=` and come from the browser's cache on the next full page load. (R11)
- `rwfw vendor add` ends with `Import it as "chart.js".` when a template of the app calls `importmap()`.
  (R11)

### Fixed

- An error inside a component or another `include` reached the log and the template error page as
  "could not render include", without its reason. Both now list each cause under it. (R08)
- The links between the login and register pages lost the part of `return_to` after its first `&`: they
  wrote `?return_to={{ return_to }}`, escaped for HTML but not for the URL. They use `route()`. (R07)
- A form posted without Turbo got `403 CSRF token missing or invalid` even with its `_csrf` field: the
  middleware read only the `X-CSRF-Token` header. Without the header it now checks the field of a
  form-encoded body. (R04)
- SSO logout from the default layout: the Turbo form post could not follow the redirect to the provider's
  `end_session_endpoint`, so the screen stayed signed in and the provider kept its session. (R04)
- The SSO start ran on hover (prefetch) and up to three times per click (prefetch, Turbo's failed
  `fetch` of the provider, reload), calling the provider and storing an OIDC state row each time. (R04)
- The layouts wrote `{"value": "RWFW"}` where `app_title` was missing: MiniJinja's `default` takes its
  fallback by position, and `default(value="RWFW")` passed it a map. They use `default("RWFW")`. (R05)

## 0.1.0-alpha.9 (2026-12-06)

### Added

- `rwfw docs [<topic>] [--path]` prints the guides of the RWFW version in `Cargo.lock`, read from the
  `rwfw-core` that `cargo metadata` resolves. Two `rwfw-core` in one app are now an error that names
  both, instead of a type mismatch far from the cause. (R02)
- `rwfw agents sync` writes the RWFW block in `AGENTS.md` and `CLAUDE.md` and the `rwfw-module`,
  `rwfw-frontend`, `rwfw-auth`, `rwfw-scaffold` and `rwfw-upgrade` skills in `.agents/skills/` and
  `.claude/skills/`, leaving everything else (the `dev-workflow` block and skills included) alone. (R02)
- Generated apps ship those files and a README section, "Working with Coding Agents". (R02)
- `rwfw-core` packages its guides under `docs/`. (R02)
- `docs/MODULES.md`: a module end to end (registration, file-based routes, migrations, permissions,
  templates, `rwfw new module`). (R02)

### Changed

- The generated config points at `rwfw docs auth` instead of `docs/AUTH.md`, a file the app does not
  have. The generated README names the migration ledger correctly (`rwfw_migrations`).
- `crates/rwfw-cli/template-assets/` holds symlinks instead of copies.

### Removed

- `rwfw_core::inertia`, the compatibility shim kept for one alpha: `Inertia`, `inertia::shared` and
  `prelude::Inertia`. Use `rwfw_core::view::shared` and `RedirectExt`, as in the 0.1.0-alpha.8 notes of
  `UPGRADING.md`. (R01)
- `scripts/sync-cli-template-assets.sh`, which the symlinks made unnecessary.

## 0.1.0-alpha.8 (2026-12-05)

### Security

- `auth_sessions.token` stores the SHA-256 of the session cookie instead of the cookie, and lookups
  compare the hash. A copy of the table no longer works as a set of cookies. Migration
  `202612050001_hash_session_tokens` converts existing rows on Postgres and drops them on SQLite. (S01)
- `auth.password_login`, `auth.registration` and `auth.sso` turn the sign-in routes off (404). (S01)

### Changed

- Shared props moved from `rwfw_core::inertia::shared` to `rwfw_core::view::shared`.
  `InertiaSharedProps` is now `SharedProps`, and `inertia_shared_middleware` is now
  `shared_props_middleware`. (R01)
- The `auth` module and the generated `shop` example redirect with `Redirect::to(..).with_*(..)`.
- An `auth:` config section that does not parse turns the sign-in routes off and logs an error, instead
  of falling back to the defaults silently. (S01)
- `rwfw new app` outside a RWFW checkout makes the app depend on the crates.io release of the CLI,
  pinned exactly (`=0.1.0-alpha.8`). `rwfw new module` falls back to the same pin.

### Added

- `rwfw_core::view::RedirectExt`: `with_success`, `with_error`, `with_info` and `with_flash` on axum's
  `Redirect`. Exported from the prelude together with `FlashData`.
- `rwfw_core::auth::session_token_hash`, for apps that write `auth_sessions` rows themselves. (S01)
- `docs/AUTH.md`: sessions and the sign-in switches. Generated apps list the three switches in their
  config.
- `docs/ROADMAP.md`: what RWFW takes from Laravel Rust, and in which order.
- RWFW is on crates.io: `rwfw-core`, `rwfw-shared`, `rwfw-macros`, `mod-auth`, `rwfw-tauri` and
  `rwfw-cli` (`cargo install rwfw-cli --version 0.1.0-alpha.8`). The dogfood app and the example
  modules are `publish = false`. Release steps in `docs/DISTRIBUTION.md`.
- `scripts/set-version.sh` and `scripts/sync-cli-template-assets.sh`.

### Removed

- `rwfw_tauri::serve_in_background`, which booted the dogfood app and tied `rwfw-tauri` to it. Use
  `serve_in_background_with(config, my_app::build_router)`; `desktop::attach` is unchanged.

### Deprecated

- `rwfw_core::inertia` (the whole module) is a compatibility shim, removed in 0.1.0-alpha.9. See
  [UPGRADING.md](UPGRADING.md#010-alpha7--010-alpha8).
