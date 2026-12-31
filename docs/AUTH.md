# Auth: sessions and sign-in routes

The `auth` module signs people in with email and password, with registration, or through OIDC SSO
([SSO.md](SSO.md)). Every path ends the same way: RWFW creates a session and sets the `rwfw_session`
cookie (`HttpOnly`, `SameSite=Lax`, `Secure` outside development).

It also mails links (0.1.0-alpha.24): "Forgot your password?", invites, the confirmation of the email, its
change and, since 0.1.0-alpha.34, a link to sign in, each turned on in the `auth:` config ("Links by mail"
below). Since 0.1.0-alpha.35 it also lets someone without an account open one resource ("Guests" below).

## What the database keeps

`auth_sessions.token` stores the SHA-256 of the cookie value, in lowercase hex. The cookie value
itself never reaches the database, so a dump or a leaked backup holds nothing that works as a cookie.

`rwfw_core::auth` hashes for you:

| Function | Takes | Does |
|---|---|---|
| `create_session(db, user_id, ttl, provider, id_token)` | — | stores the hash, returns the token for the cookie; `auth_method` is `other`. With mod-auth, call `mod_auth::entry::enter` ("One way in" below) |
| `create_session_by(db, user_id, ttl, method, provider, id_token)` | — | the same, with the `auth_method` given |
| `find_current_user(db, token)` | the cookie value | looks the session up by its hash |
| `find_current_user_by_hash(db, hash)` | the hash of the cookie value | the same, for code that keeps the hash and never the cookie (the live pages do) |
| `session_oidc(db, token)` | the cookie value | provider and `id_token` of an SSO session |
| `delete_session(db, token)` | the cookie value | deletes the session (logout) and gives its user's id, `None` when no session had the token |

An app that writes `auth_sessions` rows itself must store `rwfw_core::auth::session_token_hash(&token)`,
never the token:

```rust
let token = my_token_generator();
let stored = rwfw_core::auth::session_token_hash(&token);
// INSERT INTO auth_sessions (user_id, token, expires_at) VALUES ($1, $2, $3) with `stored` as $2;
// the cookie carries `token`.
```

Such a row has no `auth_method` and no `authenticated_at`: the request sees both as `None`.

A row that stores the token in clear text is never found: the cookie goes through the hash before the
lookup.

`auth_sessions.auth_method` and `authenticated_at` say how and when a session started (mod-auth's
migration `202612250001`). The boot stops without them: "the column auth_sessions.auth_method is missing:
run migrate (mod-auth 202612250001)".

The links mod-auth mails work the same way: `auth_tokens.token_hash` is the SHA-256 of the token in the
link. Two columns of `auth_users` come with them:

- `email_verified_at`, **the mark**: when the account proved it reads its mailbox (a link, a provider that
  confirmed the email, a support command). `CurrentUser::email_verified` reads it.
- `credentials_changed_at`: when a flow last signed the account out for safety ("Sessions, the event and
  your own tokens" below).

Every email is stored with its domain in canonical form (punycode, lowercase), and every search goes by
`rwfw_core::auth::email_key`, so `Ana@Example.COM` and `ana@example.com` are one account.

## One way in

`mod_auth::entry::enter(state, conn, user_id, method)` creates the session of every sign-in of mod-auth and
gives the token of the cookie. `mod_auth::entry::signed_in(&state, response, &token)` puts the cookie on the
answer, after the commit. `conn` is the transaction that proved who the person is, when there is one.

| `mod_auth::entry::Method` | `auth_method` | Sign-in |
|---|---|---|
| `Password` | `password` | email and password |
| `SignUp` | `sign_up` | a sign-up that signs in at once |
| `EmailConfirmation` | `email_confirmation` | the link that confirmed the email |
| `EmailLink` | `email_link` | a sign-in link |
| `Invite` | `invite` | an invite that signs in |
| `Sso { provider, id_token }` | `sso` | a provider; the logout sends the `id_token` back to it |
| `OrgSso { connection }` | `org_sso` | the provider of the person's organization ([SSO.md](SSO.md#the-sign-in-of-each-organization)) |
| `Other(name)` | `name` | a way in of the app's own |

An app with a way in of its own (a device's code, its own invite) uses `enter` in place of
`create_session`:

```rust
use axum::response::{IntoResponse, Redirect};
use mod_auth::entry::{self, Method};
use sea_orm::TransactionTrait;

let txn = state.db.begin().await?;
// ... the app checks the person and finds `user_id` ...
let token = entry::enter(&state, &txn, user_id, Method::Other("device")).await?;
txn.commit().await?;
Ok(entry::signed_in(&state, Redirect::to("/home").into_response(), &token))
```

`enter` only creates the session: it checks nothing and counts in no limit.

### How and when the session started

`CurrentUser::auth_method` (`Option<String>`) and `CurrentUser::authenticated_at`
(`Option<chrono::DateTime<chrono::Utc>>`) come from the session of the request. Both are `None` without a
session and in a session made before the migration. They are not serialized with the user.

To ask again before a sensitive action, put `rwfw_core::auth::Confirmed` in the handler. It asks each account
for what it has: a code, the password, or a new sign-in
([SECOND_FACTOR.md](SECOND_FACTOR.md#the-confirmation-before-a-sensitive-action)).

### Two-step sign-in

With `auth.second_factor.enabled`, a person may turn on the code of an authenticator app, and some roles may
have to. No way in changes, an app's own included: the session of that account opens nothing before the code.
The guide is [SECOND_FACTOR.md](SECOND_FACTOR.md).

### Blocking an account

`accounts::block` closes an account: a disputed charge, a person who left the company, a stolen account. It works
in every door, the app's own included, and there is nothing to turn on.

```rust
use mod_auth::accounts::{self, Block};

let tx = state.db.begin().await?;
accounts::block(&state, &tx, person, Block::by(&operator.email, "a disputed charge")).await?;
tx.commit().await?;

accounts::unblock(&tx, person, &operator.email).await?;     // later, in another transaction
```

**Whoever is blocked is nobody**, whatever they show:

| What | What happens |
|---|---|
| a session: a page, a live page, a socket | every page goes to `/auth/blocked`, but the sign-out; 403 `account_blocked` in JSON |
| the id of the person: a device token, a job, `Authz` | `find_user_by_id` gives `None`, and `user_has_permission` gives `false` |
| a socket or a data stream the app gave a `.user(..)` | it does not open, and an open one stops with `denied`, whatever its `.recheck` says |
| `LoginUserUseCase::execute` and `LocalAuthStrategy`, in a door of the app's own | 403 `account_blocked`, after the right password |
| a personal API token | 401, as a revoked one |

A sign-in still makes a session, and that session opens the page of the block alone. So only who gave the right
password, or came by the provider, learns of it: a wrong password and a request for a link answer as always. The
page (`auth/blocked`) shows neither who blocked nor why. An app copies it to say how to reach its support.

**In the transaction of the block:**

- `blocked_at`, `blocked_by` and `blocked_reason` (up to 500 characters) of `auth_users` are written;
- the sessions end and `credentials_changed_at` is written, which stops the personal API tokens and what the app
  issues and compares with it;
- the links already mailed stop, but the undo of a change of email, which protects the owner;
- the guest accesses with this account behind end, and the ones given to its email, when the email is confirmed;
- the open pages stop within 2 s of the commit.

It gives `false` for an account that is blocked already, and who and why stay as they were. It refuses the last
account with the role `admin` that is not blocked (`BlockError::LastAdmin`).

**While it lasts**, no link and no notification goes by mail (`skipped: blocked`), but one with the address fixed
by `mail_to`. The bell keeps them. The email stays taken, and an invite to it as a guest is refused
(`GuestError::Blocked`, a 422 on `email` that does not say why; no other refusal has its text, so whoever may
invite can guess it). An email the account proves meanwhile (the undo of a change, `auth confirm-email`) loses its
guest accesses too. A job in the queue runs, and its checks for the person see nobody. The API tokens of a resource
go on, in review.

**`unblock`** lets the person sign in as before, with the same password, provider, second factor and roles. The
sessions, the links, the API tokens and the guest accesses do not come back.

- Look for the person in `auth_users` by the id and check that the operator may block them: `block` checks only the
  last admin.
- The app that mails the person about it sends its own mail, to `mail_to(address)`.
- SQL of the app that reads `auth_sessions` checks `blocked_at`, or gives way to `find_current_user`.

## Turning sign-in routes off

An app that signs people in some other way (its own login, an invite-only registration) turns off the routes it does not use. All three are on by default:

```yaml
auth:
  session_ttl: 86400
  password_login: true   # POST /auth/login with email and password
  registration: true     # POST /auth/register
  sso: true              # /auth/sso/*
```

- A route that is off answers 404 with no body, the same as a route that does not exist, before the form is
  read (`PasswordLoginOn` and `RegistrationOpen` in `mod-auth`).
- `GET /auth/login` and `GET /auth/register` keep answering, so an app can override their templates
  (`auth/login`, `auth/register`). The default templates get `passwordLogin`, `registration` and
  `ssoProviders`, and hide whatever is off. `auth/login` also gets `passwordReset`, `loginLink` and `orgSso`.
- `sso: false` turns the SSO routes off even when `oidc.providers` lists providers.
- `org_sso: true` adds `/auth/sso`, where each organization of the app signs its people in by its own provider. It is
  off by default ([SSO.md](SSO.md#the-sign-in-of-each-organization)).
- Logout (`POST /auth/logout`) stays on.

An `auth:` section that does not read (for example `session_ttl: "one day"`) stops the boot, with the
key in the message (0.1.0-alpha.24; it used to turn the routes off and log). An app with no `auth:`
section gets the defaults.

## Links by mail: reset, invites, sign-in, confirmation and change

Five switches of the `auth:` config, all off in mod-auth. The config of a new app (`rwfw new app`) turns on
four of them (0.1.0-alpha.24); `login_link` stays off:

```yaml
auth:
  password_reset: true            # "Forgot your password?"
  invites: true                   # the app mails an invite to accounts it made
  login_link: true                # "Send me a link to sign in"
  email_confirmation: required    # off | optional | required
  email_change: true              # an account changes its email by a link to the new address
  password_reset_for_sso: false   # an account that signs in only by SSO may get a password by a reset
  password_reset_ttl: 3600        # seconds a link works: 300 to 86400
  login_link_ttl: 900             # 300 to 3600
  invite_ttl: 259200              # 3600 to 604800
  email_confirmation_ttl: 86400   # 3600 to 604800, the link of a sign-up included
  email_change_ttl: 86400         # 600 to 86400
```

Each switch turns on its routes:

| Switch | Routes |
|---|---|
| `password_reset` | `/auth/password/forgot` |
| `password_reset`, `invites` or `email_change`, with `password_login` | `/auth/password/reset/{token}`: the reset, the invite and the end of an undo set the password there |
| `login_link` | `/auth/link`, `/auth/link/{token}` |
| `invites`, without `password_login` | `/auth/invite/{token}` |
| `email_confirmation` other than `off` | `/auth/email/pending`, `/auth/email/sent`, `/auth/email/resend`, `/auth/email/confirm/{token}` |
| `email_change` | `/auth/email/change`, `/auth/email/change/{token}`, `/auth/email/revert/{token}` |

A route that is off answers 404, as the switches of sign-in do. `password_reset` and `email_change` need
`password_login`: with it off they stay off, and the boot warns. `invites` needs `password_login` or
`login_link`: with both off it stays off, and the boot warns. `login_link` does not need
`password_login`. A time out of its range stops the boot, with the range in the message.

**What they need.** With any of the five on:

- **A mail transport** (`mail.transports`, [MAIL.md](MAIL.md)). In production without one the boot stops
  with "mail has no transport", naming the mails, and "set mail.transports or turn them off". In
  development the mail goes to the log.
- **`app.url`.** Every link is absolute, made from `app.url` (or from `auth.links`, below), never from the
  request's `Host`, so a forged header cannot point a link elsewhere.
- **`RWFW_SECRET_KEY` in production.** The boot stops without it: it keys the limits and the throttle of
  the requests, whose keys are emails.
- **A worker that serves the `mail` queue.** Every request from a form that mails (forgot, sign-up,
  resend, change, sign-in link) only validates, counts its limits and enqueues the job
  `auth.link_request`; the worker looks the account up and decides what to mail. The answer and its time are then the same with and
  without an account. `rwfw dev` and the role `all` run a worker; a `web` process alone does not
  ([JOBS.md](JOBS.md)). A request that waited 15 minutes dies instead of mailing a link late. The job
  keeps one request a minute per address and purpose (`throttle = "60s"`), and its arguments are
  `sensitive`: the password hash of a sign-up leaves them when the job ends.

The desktop shell of `rwfw new app --tauri` turns the five off with `with_override` before it builds the
app: it reads the same `config/*.yaml` and sends no mail. A shell made before 0.1.0-alpha.34 does not have
the line of `login_link` ([UPGRADING.md](../UPGRADING.md)). A switch turned off kills its mails still in the
queue (`when`, [MAIL.md](MAIL.md)).

### Password reset

The login page shows "Forgot your password?" when `passwordReset` is in its context. An app with its own
`auth/login` template adds the link:

```jinja
{% if passwordReset %}<a href="{{ route('/auth/password/forgot') }}">Forgot your password?</a>{% endif %}
```

1. `POST /auth/password/forgot` answers the same for any email: "If an account uses this email, we sent a
   link to reset its password. The link works for 60 minutes."
2. The worker mails `auth.password_reset` to an account with a password, or with neither a password nor an
   SSO identity. An account that signs in only by SSO gets `auth.sso_only`, which names its providers,
   unless `password_reset_for_sso` is on. An email without an account gets nothing.
3. `GET /auth/password/reset/{token}` checks the token without spending it, because mail scanners open
   links. An invalid, expired or used token shows "This link is invalid or has expired. If you just used
   it, sign in.", with the way to ask for another. A valid one shows the form, with the account's email in
   a read-only field so the password manager saves the right pair; its title is "Set your password" for an
   account without one.
4. `POST /auth/password/reset/{token}` checks the new password (8 characters at least, and the
   confirmation) before it spends the token, so a mistake comes back to the same page. Then, in one
   transaction: it spends the token, writes the hash, writes the mark if the account had none (the link
   proved the mailbox), deletes the SSO identities whose provider did not confirm the email (since
   0.1.0-alpha.35 also in an account that had the mark), signs every session out, deletes the account's
   links (a pending change of email too, but not the undo of one), writes `credentials_changed_at` and
   publishes `auth.sessions_revoked`. An account that had a password gets `auth.password_changed`.
5. The sign-in limits of the email start over from this address, and the login page says "Your password
   was changed. Sign in with the new one." (or "Your password is set. Sign in with it.").

### Invites

An account that someone else creates (an admin, an invite) is made without a password and gets a link, with
`invites: true`:

```rust
let txn = state.db.begin().await?;
let user_id = mod_auth::accounts::create_without_password(&txn, "Ana", "ana@example.com").await?;
mod_auth::links::send_invite(&state, &txn, user_id).await?;
txn.commit().await?;
```

What the link does depends on the app:

- **With `password_login`**, it opens the reset page, titled "Set your password". Setting it confirms the
  email.
- **Without `password_login`, with `login_link`**, it opens `/auth/invite/{token}`, which signs in. The page
  shows the account and who invites, when the app says it, and the button "Accept and sign in". The `GET`
  spends nothing.

`create_without_password` refuses an email that an account already uses, by its canonical form
(`AccountError::EmailTaken`), and one that is not an address. `send_invite` makes the token (`invite_ttl`)
and sends `auth.invite` in the caller's transaction: a rollback takes both. It refuses with:

| `LinkError` | When |
|---|---|
| `Off` | `invites` is off |
| `NoAccount` | no account has the id |
| `InvalidEmail` | the stored email is not an address |
| `HasPassword` | the account has a password: send a reset |
| `SsoAccount` | the account has an SSO identity |
| `AlreadyConfirmed` | without `password_login`, the account has the mark |
| `TooMany` | the fourth invite in 24 hours, with and without `password_login` |

`TooMany` counts the invite links of the account that still work and were made in the last 24 hours: with
an `invite_ttl` shorter than a day, an expired one no longer counts. The links already sent keep working. An
app with a "send again" button handles this error.

**Who invites.** `send_invite_from` takes a text that the mail and the page of an invite that signs in show:

```rust
mod_auth::links::send_invite_from(&state, &txn, user_id, "Marina, of Studio North").await?;
```

The text becomes one line of at most 120 characters. It is left out whole, without an error, when a word of
it reads as the address of a site: it has `://`, or a dot followed by two letters or more
(`a.test/b`, `x@a.test`, also `Dr.Silva` without the space). The invite is then sent without it.

**Accepting an invite that signs in.** The `POST` locks the account and signs in only while the invite's
address is still the account's and the account has no mark, no password and no SSO identity. It writes the
mark, signs other sessions out, deletes the account's other invites, starts the session and goes to
`/home`. The first way in, by an invite or by a sign-in link, gives the mark, so the other invites stop
working. A link that no longer serves shows the invalid link page, which offers a sign-in link when
`login_link` is on. With another account signed in, the page asks to sign out first.

`links::send_password_reset(&state, &conn, user_id)` and `links::send_email_confirmation(&state, &conn,
user_id)` send the other two links the same way, for an app's own flows. These mail at once, from the
caller's transaction, without the limits of the forms.

### Sign-in link

With `login_link: true`, a person who has an account asks for a link and signs in with it. It does not need
`password_login`. The login page links to it ("Send me a link to sign in"); without `password_login`, the
login page itself has the form that asks for the link. An app with its own `auth/login` template adds:

```jinja
{% if loginLink %}<a href="{{ route('/auth/link', return_to=return_to) }}">Send me a link to sign in</a>{% endif %}
```

1. `POST /auth/link` counts its limits, enqueues the request and gives the same answer for any email: "If
   an account uses this email, we sent a link to sign in. If you asked a moment ago, use the last email. The
   link works for 15 minutes." A `return_to` that is a path of the app goes with the link. Anyone may ask for
   a link to any address, so anyone may choose that path: as with every `return_to`, no `GET` of the app
   should change anything.
2. The worker mails `auth.login_link` to the account. An email without an account gets nothing, and no
   account is made. An account that already has three sign-in links alive gets nothing and loses none: who
   asks without end does not keep the owner out, who signs in by any of the three. An account that signs in
   only by SSO gets `auth.sso_only` instead.
3. `GET /auth/link/{token}` shows who signs in and spends nothing. What it asks for depends on the account:

| The account | The page |
|---|---|
| has the mark, or no password | one button, "Sign in" |
| has a password and no mark, `password_login` on | the account's password, or a new one in its place |
| has a password and no mark, `password_login` off | a notice and the button "Sign in and remove the old password" |
| signs in only by SSO | the invalid link page |
| another account is signed in | both addresses, and the button to sign out first |

4. `POST /auth/link/{token}`, in one transaction with the account locked, spends the link, deletes the
   account's other sign-in links and starts the session. It goes to the `return_to`, or to `/home`.

Someone may have signed up with another person's email and a password of their own. That is why the link
alone does not sign in to an account with a password and no mark:

- the **password** typed on the page counts in the sign-in limits of the email, and a wrong one leaves the
  link alive;
- a **new password** (8 characters at least, with its confirmation) replaces the old one, deletes the
  account's other links (not the undo of a change) and sends `auth.password_changed`;
- **without `password_login`**, the old password is removed, and so are the account's other links.

An account without the mark gets it here: its other sessions are signed out, and the SSO identities whose
provider did not confirm the email are deleted, the only one included. An account that has the mark signs in
and keeps its other sessions. If the account changes between the page and the `POST`, nothing is spent and
the page is shown again (409 `account_changed` in JSON).

**"Only by SSO"** is an account with an identity of a provider that is on now (`auth.sso`, and the provider
in `oidc.providers`) and confirmed the email, and with no password that signs in: it has none, or
`password_login` is off. In an account without the mark, the confirmation counts only for the account's own
address: a stranger who made the account by SSO may have changed the email at the provider to one of
theirs. A link would go past the provider's block and its second factor. The `admin` account follows the
same rules as any other.

### Email confirmation

`auth.email_confirmation` has three modes:

| Mode | Sign-up | A user without the mark |
|---|---|---|
| `off` (default) | as before: signs in at once; "Email already taken" | a `CurrentUser` like any other |
| `optional` | mails a link; the worker makes the account, without the mark | a `CurrentUser` with `email_verified: false`; `Verified` refuses it |
| `required` | mails a link; the account is made when the link is opened | signs in, and is a `PendingUser`: the request has no `CurrentUser` |

In every mode the mark is written by whatever proves the mailbox: a reset, an invite, a sign-in link, a
confirmation, a change of email, a provider that confirmed the email ([SSO.md](SSO.md)) and
`rwfw auth confirm-email`.

**The extractors** (`rwfw_core::auth`):

| Extractor | Takes | Without it |
|---|---|---|
| `CurrentUser` | a signed-in user; in `required`, a confirmed one | the login page; a pending user goes to `/auth/email/pending` |
| `Verified` | a signed-in user with the mark, in any mode | `/auth/email/pending`, or 403 `email_not_confirmed` in JSON |
| `SignedIn` | any signed-in user, pending or not | the login page |

`Verified` in `off` answers 403 without a page to go to: do not use it there. `SignedIn` is for pages a
pending user must reach, as the confirmation's and the logout.

**How `required` works.** A user without the mark is put in the request as `PendingUser(CurrentUser)`,
not as `CurrentUser`. Everything that reads `CurrentUser` sees nobody, without a change: the extractor,
the rules of `#[input]` (the app's too), `Authorize::user()`, the scope and `ScopedDb`, the limits
`By::User`, `require_auth` and the app's own code. Only the places that answer a refusal look at the
pending user and send it to `/auth/email/pending` instead of the login page, or answer 403
`{"error": "email_not_confirmed", "code": "email_not_confirmed"}` to JSON and to live validation. The
shared props of the layout carry `auth.user.email_verified`.

**A user the app builds itself** (a device token, an API key, `find_user_by_id`) goes through the same
rule:

```rust
let Some(user) = rwfw_core::auth::find_user_by_id(&state.db, user_id).await? else {
    return Err(AppError::Unauthorized("unauthenticated".into()));
};
let user = match rwfw_core::auth::admit(user, &state) {
    Ok(user) => user,
    Err(_pending) => return Ok(rwfw_core::auth::pending_refusal(path, &headers, true)),
};
```

`CurrentUser` is `#[non_exhaustive]`: code that builds one calls `CurrentUser::new(id, name, email)`, which
is confirmed, and `.verified(false)`, `.roles(..)` or `.permissions(..)`.

**Sign-up with the confirmation on.** `POST /auth/register` validates, counts `auth.register.ip` and
`auth.register.email`, hashes the password and enqueues the request. It answers 303 to `/auth/email/sent`:
"Check your email: we sent a link to ana@example.com to continue." Nobody signs in, and neither the
answer nor the live check says whether the email has an account. The worker mails the owner of an
email that has one `auth.account_exists`, with the links to sign in and to reset. Without an account:

- in `required`, the link carries the name and the password hash, and **the account is made when it is
  opened**. Whoever signs up with someone else's email cannot sign in to learn whether the account existed,
  cannot hold the email, and cannot become the first admin;
- in `optional`, the worker makes the account without the mark (the first account becomes admin) and
  mails the link.

**The link.** `GET /auth/email/confirm/{token}` spends nothing. For a sign-up it asks for the password
chosen and shows "Create my account": the account is made with the mark, signed in, and the home page says
"Your account is ready." (or "This email already has an account. Sign in." if one took the email
meanwhile). For an account that exists:

- signed in as its owner: a button, and "Your email is confirmed.";
- not signed in, and the account has a password: the password, then "Confirm and sign in". Holding the
  mailbox does not confirm an account whose password someone else chose, and a mail scanner confirms
  nothing. The password counts in the sign-in limits of the email;
- not signed in, and the account has no password: "Sign in, then open the link again.";
- signed in as someone else: "You are signed in as x@example.com. Sign out to confirm the other account.";
- confirmed already: "Your email is already confirmed."

Confirming signs the account's other sessions out and applies the rule of the identities ("SSO and the
mark" below).

**The pending page.** `/auth/email/pending` says "Confirm your email" with the address masked
(`a***@example.com`) when a link is alive, or shows "Send me a link". Its GET never mails, because Turbo
prefetches links. `POST /auth/email/resend` takes the email from the session, or from a field when
nobody is signed in (on `/auth/email/sent`), and answers "If this email needs confirming, we sent a new
link." Someone stuck there without the mail is confirmed by `rwfw auth confirm-email <email>`.

**Accounts made before 0.1.0-alpha.24** have no mark: the migration does not guess. In `required`, those
with a password are pending at their next sign-in, until they open a link. The process that runs the
worker warns once per boot, "12 accounts with a password have no confirmed email: see UPGRADING", where
the SQL to mark them is.

### Change of email and its undo

With `email_change: true`, an account changes its email at `/auth/email/change`. **The change needs the
mark**: an account that never proved its mailbox would mail links to any address, and accounts are free.
The page shows the form only to an account with the mark and a password. An account without the mark gets
"Confirm your email first", one that signs in only by SSO gets "Your account signs in with SSO; its email
comes from the provider.", and one without a password and an identity (an invite not yet used) gets "Set
your password first".

1. `POST /auth/email/change` takes the new email and the current password, counts
   `auth.email.change.user` and answers "We sent a link to the new address. The change happens when you
   open it." The worker mails the new address in every case: `auth.email_change` with the link when it is
   free, `auth.account_exists` to its owner when an account uses it. So neither the answer nor its time
   says whether the address has an account. The current address gets `auth.email_change_requested`.
2. `GET /auth/email/change/{token}` needs the session of the account that asked. Without one it says "Sign
   in, then open the link again." (without a `return_to`, which would carry the token into the login
   page's URL); with someone else's, it asks to sign out.
3. `POST /auth/email/change/{token}`, in one transaction, spends the token, checks that the new address is
   still free ("This email is already in use" when it is not), changes the email, writes the mark, deletes
   the account's other links, signs the other sessions out and publishes the event. The home page says
   "Your email is now n@example.com."
4. The old address gets `auth.email_changed`, with **a link to undo the change, which works for 7 days**.

**The undo belongs to the old address.** While it lives, the old email stays reserved: no sign-up, SSO
or change takes it, and a second change, or a reset through the new address, does not cancel it. A
second change mails the old address a notice without a new link: the undo that counts is the first
address's.

`GET /auth/email/revert/{token}` asks "Undo the change of your account's email to n***@example.com? This
signs out every device and asks for a new password." Its `POST` puts the old email back, whatever the
email is now, and **deletes the password, every session, every link and every SSO identity** of the
account: whoever changed the email may have linked a provider of their own. It writes
`credentials_changed_at`, publishes the event, and opens the reset page to set a new password. A reset
cancels a pending change (its link stops working), not an undo.

### SSO and the mark

An SSO sign-in no longer links an identity to an account by the email alone. The rules, with the cookie
that ties a sign-in to the browser that started it, are in "User Policy" of [SSO.md](SSO.md). In short: the
provider must have confirmed the email, and the account must not be someone else's (it has the mark, or
no password, or the browser is signed in to it). Otherwise the callback answers "An account already uses
this email. Sign in with its password, then use Google again." (or "Sign in with your usual method.", or
"Ask an administrator." in an app without the password sign-in).

When an account gets the mark, by any path:

- its SSO identities whose provider did not confirm the account's address are deleted, another one at the
  provider that confirmed it included. An identity that is the only way in (no password, no other identity) stays,
  marked as confirmed, unless the mark comes from a sign-in link or an invite that signs in, which are
  another way in;
- a sign-in link or an invite that signs in also ends the invites of the account that still work;
- its other sessions are signed out, `credentials_changed_at` is written and the event is published. A
  session that signed in by an identity someone planted does not outlive it.

### Sessions, the event and the app's own tokens

| Function (`rwfw_core::auth`) | Does |
|---|---|
| `revoke_sessions(db, user_id, keep)` | deletes the user's rows of `auth_sessions`, but the one of the token `keep` |
| `mark_credentials_changed(db, user_id)` | writes `credentials_changed_at = now`, in the caller's transaction |
| `credentials_changed_at(db, user_id)` | reads it |

Every flow that signs an account out for safety writes `credentials_changed_at` in its transaction: a
reset, a confirmation by link, a change of email and its undo, a mark from SSO, from a sign-in link or from
an invite that signs in, a block and its end, the support commands. An
app that issues its own credentials (a device token, an API key) refuses those issued before it:

```rust
// Nobody: the account is gone, or blocked.
if rwfw_core::auth::find_user_by_id(&state.db, key.user_id).await?.is_none() {
    return Err(AppError::Unauthorized("revoked".into()));
}
if let Some(changed) = rwfw_core::auth::credentials_changed_at(&state.db, key.user_id).await? {
    if key.issued_at < changed {
        return Err(AppError::Unauthorized("revoked".into()));
    }
}
```

The API tokens of the framework need none of this: a change of `credentials_changed_at` stops a person's
personal tokens ([API_TOKENS.md](API_TOKENS.md)).

The flows also publish `auth.sessions_revoked` on the bus (`publish_in`, the user's id as payload), so a
process can close what it holds open, such as a socket of that user. The bus delivers at most once, and on
SQLite only in the process: the column is the truth, the event a hint. The commands below have no bus and
only write the column.

**The live pages.** An open `<x-stream>` checks its session and its channels' rules again on these
notices, every `streams.recheck_secs` (300) and at the end of its lifetime ([STREAMS.md](STREAMS.md),
"Revocation and checks"). A page that lost its access refreshes, and its GET goes to the login or to the
403.

- The logout publishes `auth.signed_out` with the user's id (`rwfw_core::streams::SIGNED_OUT`), the
  OIDC logout too. The streams of that session stop; the person's other sessions check and stay. It is
  not `auth.sessions_revoked`, which says "close everything the person has open": signing out on the
  phone does not close the desktop's socket. A failure to publish goes to the log and does not fail
  the logout.
- Code that changes someone's access (a role taken away, a permission, a deactivation, a membership
  that ended) tells the open pages, in the same transaction:

  ```rust
  rwfw_core::streams::recheck_user(&state.bus, &db, user_id).await?;  // one person
  rwfw_core::streams::recheck_all(&state.bus, &db).await?;            // a permission left a role
  ```

  The pages of that user check within 2 s; `recheck_all` spreads the checks of every page over up to
  30 s. The role functions of `rwfw_core::auth` (`assign_role`, `grant_permission_to_role`) do not call
  them, because they do not take the bus. A change made outside the app's code, such as SQL by hand,
  reaches the open pages at the periodic check.

### Support commands

| Command | Does |
|---|---|
| `rwfw auth send-reset <email>` | enqueues a reset link for the account: "Queued a reset link for a***@example.com (job ..); the worker sends it." It refuses an email without an account, an SSO-only account (unless `password_reset_for_sso`) and an app with `password_reset` off. The admin never picks or sees the password, and the user's own requests do not hold it back. |
| `rwfw auth confirm-email <email>` | writes the mark, signs the account out and applies the rule of the identities: the way out for someone stuck on the pending page without the mail |
| `rwfw auth reset-second-factor <email> --by <who> --reason <why>` | takes the second factor of the account out, for whom lost the phone and the recovery codes ([SECOND_FACTOR.md](SECOND_FACTOR.md#who-lost-the-phone-and-the-codes)) |
| `rwfw auth block <email> --by <who> --reason <why>` | blocks the account ("Blocking an account" above). A page that is open may still get updates until its next check (`streams.recheck_secs`, about 5 minutes), and no click passes |
| `rwfw auth unblock <email> --by <who>` | lets it back |
| `rwfw auth org-sso list`, `confirm-domain` and `remove-domain` | the providers the organizations connected, and the domains each one speaks for ([SSO.md](SSO.md#confirming-a-domain)) |
| `rwfw auth create-admin --update-password` | also signs the admin's sessions out and writes `credentials_changed_at`; the account it creates, or promotes with a new password, gets the mark |

They run in the app's binary (`__rwfw auth:send-reset ..`), so use the CLI of the app's version.

### The texts

The pages, mails, subjects, flashes, validation errors and limit messages of the module come from the
catalog, under `auth.*`, in `en` and `pt-BR`. `app.locale` chooses, and the app's catalog overrides one key
at a time ([I18N.md](I18N.md)).

### The mails

Eleven Mailables, all `sensitive`, each on while its switch is:

| Name | To | Sent when |
|---|---|---|
| `auth.password_reset` | the account | a reset is asked |
| `auth.login_link` | the account | a sign-in link is asked |
| `auth.sso_only` | the account | a reset or a sign-in link is asked for an account that signs in only by SSO |
| `auth.password_changed` | the account | a reset changed a password the account had, or the page of a sign-in link replaced it |
| `auth.invite` | the account | `links::send_invite`, `links::send_invite_from` |
| `auth.email_confirmation` | the account, or the address of a sign-up | a sign-up, a resend |
| `auth.account_exists` | the owner of the address | a sign-up or a change of email to an address that has an account |
| `auth.email_change` | the new address | a change is asked |
| `auth.email_change_requested` | the current address | a change is asked |
| `auth.email_changed` | the old address | a change was made; it carries the undo |
| `auth.guest_invite` | the email invited | `guests::invite`, `guests::resend`, a new link asked by the guest ("Guests" below) |

- Each mail is `auth/mail/<name>.html.j2`, `.txt.j2` and `.subject.txt.j2` in mod-auth's crate, and its
  texts are the `auth.mail.*` keys of the catalog, in `en` and `pt-BR`. To change a text, or to add a
  language, write the key in the app's `web/locales/<locale>.yaml` ([I18N.md](I18N.md)). To change a whole
  part, put a file of the same name under `crates/app/web/templates/auth/mail/` ([MODULES.md](MODULES.md)).
  `/__rwfw/mail` in development previews each one.
- The base paths, by mail: `auth/mail/password_reset` (`auth.password_reset`; `set` is true for a first
  password), `auth/mail/login_link` (`auth.login_link`), `auth/mail/sso_only` (`auth.sso_only`; `link` is
  true when a sign-in link was asked), `auth/mail/password_changed`
  (`auth.password_changed`), `auth/mail/invite` (`auth.invite`; `signs_in` is true without
  `password_login`, and `from` says who invites), `auth/mail/email_confirmation`
  (`auth.email_confirmation`), `auth/mail/account_exists` (`auth.account_exists`), `auth/mail/email_change`
  (`auth.email_change`), `auth/mail/email_change_requested` (`auth.email_change_requested`) and
  `auth/mail/email_changed` (`auth.email_changed`). `auth.guest_invite` is in "Guests" below.
- A template with a link gets `works_for`, the sentence ("60 minutes", "3 dias"), and also
  `works_for_count` and `works_for_unit` (`minute`, `hour` or `day`) for a text of its own.
  `auth.email_changed` has none of the three when it carries no undo link.
- A mail goes in the language of the request that asked for it, and `app.locale` from a command.
  `auth.account_exists` and `auth.sso_only` go to the owner of the address, so always in `app.locale`. The
  invite goes in the language of who invites; wrap `links::send_invite` in `Locale::scope` for another.
- A mail with a link expires in the queue after half the link's time, and the text says how long the link
  still works when the mail is made, so a late mail does not promise an hour it no longer has. A link
  whose mail failed is deleted.
- No text typed by someone else goes to an address nobody proved: the confirmation, the change and
  `account_exists` carry no name, so a name with a URL in it cannot ride the app's DKIM. The invite
  carries the name the app stored, and the text of `send_invite_from`, which is left out when it has the
  address of a site.
- An address in a mail or a page is masked as `n***@example.com`.
- `auth.mail.to` counts the mails asked by anybody per recipient (5 an hour), but the sign-in links, which
  count in `auth.link.to` (10 an hour): a mailbox cannot be flooded through the sum of the forms, and a
  stranger who asks for resets does not keep the owner from signing in. Over it, the mail is dropped and
  logged at `info`. The security notices
  (`auth.password_changed`, `auth.email_change_requested`, `auth.email_changed`), the support command and
  the `links::*` functions do not count, so whoever fills the slots of a mailbox does not silence them.

### The pages, their headers and JSON

The pages of a link are `auth/link_invalid`, `auth/password/forgot`, `auth/password/reset`, `auth/link`,
`auth/link_open`, `auth/invite` and `auth/email/{pending,sent,confirm,change,change_link,revert}`; an app
overrides one as it overrides the login. The pages whose path carries a token, and their JSON answers,
carry `Referrer-Policy: no-referrer` and `Cache-Control: no-store`, and
Turbo keeps no snapshot of them. Their forms post with `data-turbo="false"` and a hidden `_back` with
their own path, because without a `Referer` an error would go back to `/`: an app's copy keeps both. Drop
`/auth/password/reset/*`, `/auth/link/*`, `/auth/invite/*`, `/auth/email/confirm/*`, `/auth/email/change/*`
and `/auth/email/revert/*` from the proxy's logs: the path carries the token.

The same routes answer JSON to a request with `Content-Type: application/json` (or `Accept:
application/json` on a GET), without redirects:

| Route | Success | Errors |
|---|---|---|
| `POST /auth/password/forgot` | 202 `{"status": "accepted"}` | 422, 429 |
| `GET /auth/password/reset/{token}` | 200 `{"purpose", "email", "expires_at"}` | 404 `{"error": "invalid_token", "hint": "sign_in_if_used"}` |
| `POST /auth/password/reset/{token}` | 200 `{"status": "password_changed"}` | 404, 422, 429 |
| `POST /auth/link` | 202 `{"status": "accepted"}` | 422, 429 |
| `GET /auth/link/{token}` | 200 `{"purpose", "email", "asks", "expires_at"}`, `asks` one of `nothing`, `password`, `discard` | 403 `other_session`, 404 |
| `POST /auth/link/{token}`, with `password`, or `new_password` and `new_password_confirmation`, when asked | 200 `{"status": "signed_in"}`, with the session cookie | 401 `invalid_password`, 403 `other_session`, 404, 409 `account_changed`, 422, 429, 503 |
| `GET /auth/invite/{token}` | 200 `{"purpose", "name", "email", "from", "expires_at"}` | 403 `other_session`, 404 |
| `POST /auth/invite/{token}` | 200 `{"status": "signed_in"}`, with the session cookie | 403 `other_session`, 404, 429 |
| `POST /auth/register`, confirmation on | 202 `{"status": "check_email"}` | 422, 429 |
| `GET /auth/email/pending` | 200 `{"email", "confirmed", "link_sent"}` | 401 |
| `POST /auth/email/resend` | 202 `{"status": "accepted"}` | 422 (no email and no session), 429 |
| `GET /auth/email/confirm/{token}` | 200 `{"purpose", "needs_password", "needs_sign_in", "confirmed"}` | 403 `other_session`, 404 |
| `POST /auth/email/confirm/{token}` | 200 `{"status": "confirmed"}` or `{"status": "created"}`, with the session cookie when it signs in | 401 `invalid_password` or `sign_in_first`, 403 `other_session`, 404, 409 `account_exists`, 429, 503 |
| `GET /auth/email/change` | 200 `{"email", "offer"}`, `offer` one of `form`, `confirm_first`, `sso`, `password_first` | 401 |
| `POST /auth/email/change` | 202 `{"status": "accepted"}` | 401 `invalid_password`, 403 `email_not_confirmed` or `no_password`, 422, 429, 503 |
| `GET /auth/email/change/{token}` | 200 `{"new_email"}`, masked | 401 `sign_in_first`, 403 `other_session`, 404 |
| `POST /auth/email/change/{token}` | 200 `{"status": "changed", "email"}` | 401, 403, 404, 409 `email_taken` |
| `GET /auth/email/revert/{token}` | 200 `{"new_email"}`, masked | 404 |
| `POST /auth/email/revert/{token}` | 200 `{"status": "reverted", "set_password": "<url>"}` | 404, 409 `email_taken`, 429 |
| any protected route, in `required` | | 403 `email_not_confirmed` |
| any page but the sign-out, with the session of a blocked account | | 403 `account_blocked`; 401 where the table says 401 |
| the pages of the second factor and of the confirmation | [SECOND_FACTOR.md](SECOND_FACTOR.md#json) | |

The JSON requests are exempt from CSRF, as the others of the app. That holds because RWFW has no CORS
layer: a preflight from another origin always fails, so these routes serve **a SPA on the same origin or
a native app**. A front on another origin cannot call them from the browser, and the `SameSite=Lax` cookie
would not go with a cross-site `fetch`. Turning on CORS with credentials one day would make the exemption
unsafe.

**`auth.links`** points the links of the mails at another front, such as a native app's screens:

```yaml
auth:
  links:
    password_reset: "https://app.example.com/reset/{token}"
    email_confirmation: /welcome/{token}      # a path: app.url goes in front
    email_change: /account/email/{token}
    email_revert: /account/undo/{token}
    login: /account/sign-in/{token}
    invite: /account/invite/{token}       # without password_login; with it, the invite uses password_reset
```

Each value is a path that starts with `/` or an `https://` URL (`http://` outside production), with
`{token}` exactly once; anything else stops the boot. The screen then calls the JSON routes above with the
token.

### Their limits

| Name | Counts | Default |
|---|---|---|
| `auth.password.forgot.ip` | every reset request, by address | 10 per 15 minutes |
| `auth.password.forgot.email` | every reset request, by the email typed | 5 an hour |
| `auth.password.reset.ip` | every new password sent | 20 per 15 minutes |
| `auth.register.email` | every sign-up with the confirmation on, by email | 5 an hour |
| `auth.email.confirm.ip` | every confirmation sent | 30 a minute |
| `auth.email.resend.ip` | every resend, by address | 10 per 15 minutes |
| `auth.email.resend.email` | every resend, by email | 3 an hour |
| `auth.email.change.user` | every change asked, by account; refuses (503) while its database fails | 5 an hour |
| `auth.email.revert.ip` | every undo sent | 10 per 15 minutes |
| `auth.mail.to` | every mail asked by anybody but the sign-in links, by recipient, in the worker | 5 an hour |
| `auth.link.ip` | every request of a sign-in link, by address | 60 per 15 minutes |
| `auth.link.email_ip` | every request of a sign-in link, by the email typed and the address together | 3 per 15 minutes |
| `auth.link.to` | every mail that answers a request of a sign-in link, by recipient, in the worker | 10 an hour |
| `auth.link.open` | every `POST` of the pages of a sign-in link and of an invite that signs in, by address | 30 a minute |

The others count in memory while their database fails. The limits by email count with and without an
account, so a refusal ("Too many reset requests. Try again in 12 minutes.") says only that the address was
asked for too often. The password of a confirmation counts in the sign-in limits of the email, as a
sign-in does.

### What still tells

- **`optional` makes the account at the sign-up.** Whoever signs up with someone else's email and a
  password of their own learns, at sign-in, whether the account existed: it costs a mail in the victim's
  mailbox and a slot of two limits. The first account becomes admin with an address nobody proved. Use
  `required` where that matters.
- **A provider that does not confirm emails** (`require_verified_email: false`) makes accounts without a
  proof in every mode, and its refusal, "An account already uses this email", says the account exists.
  With the confirmation on, keep `require_verified_email: true`.
- **The provider's `email_verified` is trusted as it comes** ([SSO.md](SSO.md)).
- **A change of email tells the owner of the new address** which kind of mail came, so that person
  learns whether it has an account.
- **Three times pass the 24 hours that NIST SP 800-63B-4 gives recovery codes by email**: the 7 days at
  most of a confirmation link (24 hours by default), the sign-up's link, which keeps the password hash as
  long, and the 7 days of an undo. A confirmation proves an address and recovers no account; an undo needs
  the time for its owner to see the notice.
- **There is no global ceiling on mod-auth's mails.** `auth.mail.to` and the limits by address hold the
  flood of a mailbox; a global ceiling would drop the real resets during a flood. An app that needs more
  puts a CAPTCHA on `POST /auth/password/forgot`, `/auth/register` and `/auth/email/resend`: in front of
  them (a proxy rule or a layer of its own), with the widget in its copy of their templates.

## Rate limits on sign-in, sign-up and SSO

mod-auth declares twenty-six rate limits in its `Module::limits`, on by default: the eight of sign-in, sign-up
and SSO below, fourteen for the links by mail ("Their limits" under "Links by mail") and four for guests
([LIMITS.md](LIMITS.md)). Each counts by its
key: a limit of N per period lets N through at once, then one every period ÷ N. The limits themselves, the
client's address and the config are in [LIMITS.md](LIMITS.md) (`rwfw docs limits`).

| Name | Counts | Default | While its database fails |
|---|---|---|---|
| `auth.login.ip` | every `POST /auth/login` whose form validates, by the client's address | 20 a minute (then one every 3 s) | counts in memory |
| `auth.login.email_ip` | each sign-in attempt, by the email (lowercase) and the address together | 5 per 15 minutes (then one every 3 min) | refuses, 503 |
| `auth.login.email` | each sign-in attempt, by the email (lowercase), from any address | 100 an hour (then one every 36 s) | refuses, 503 |
| `auth.register.ip` | every `POST /auth/register`, forms that fail validation included, by address | 10 per 15 minutes (then one every 90 s) | counts in memory |
| `auth.register.check.ip` | the live check of the sign-up email (`Precognition`), by address | 60 a minute | counts in memory |
| `auth.sso.ip` | the start of `/auth/sso/*`, and a callback with an invalid `state`, by address | 30 a minute | counts in memory |
| `auth.org_sso.ip` | the form of `/auth/sso`, and a callback of an organization's provider with an invalid `state`, by address: an office comes out by one | 120 a minute | counts in memory |
| `auth.org_sso.connect` | each `org_sso::connect`, by the organization | 10 per 10 minutes | counts in memory |

All of them are sensitive: the stored key is an HMAC of the address or the email, keyed from the app's
`secret_key` (`RWFW_SECRET_KEY`), never the address or the email as they are. Without `secret_key` the
key is a plain SHA-256, which a list of emails reverses, and the boot warns in production.

**A sign-in** counts before the password is checked:

1. the form validates (`#[input]`);
2. `auth.login.ip` counts the address;
3. `auth.login.email_ip` and `auth.login.email` take their slot. The slot is taken in the same statement
   that checks the limit, so 50 attempts at once on one email check the password 5 times at most. A
   refusal of `auth.login.email` gives the slot of `auth.login.email_ip` back;
4. the password is checked;
5. the right password starts `auth.login.email_ip` over and gives back the slot of `auth.login.email`: a
   success does not count against the account. A wrong password keeps both slots. A failure that is not
   an attempt (the database, a busy password check) gives both back and answers 500 or 503.

From one address, an attacker gets 5 tries at an account and then one every 3 minutes, and 20 sign-ins
in all, then one every 3 s. The account's owner, coming from another address, is not held back by what
that address did. To lock the owner out from every address, an attacker has to fill the account's
ceiling: 100 attempts, 5 from each of 20 addresses at once, then one every 36 s to keep it full. The same
ceiling holds guesses spread over many addresses to that pace. When the client's address is unknown
([LIMITS.md](LIMITS.md)), `auth.login.email_ip` counts `{email}|?` with 30 times the limit, and the
ceiling per email still holds.

**What the person sees.** A refused sign-in goes back to the login page with "Too many sign-in attempts.
Try again in 3 minutes." on the email field, in seconds under a minute, as a wrong password does. A
request that asks for JSON gets the 429 with `Retry-After` and the message under `errors.email`. A
refused sign-up goes back to its page with "Too many sign-up attempts. Try again in N minutes.", and a
refused SSO start goes back to the login page with the message as an error flash. The callback of an SSO
sign-in is never refused, because the identity provider's code is single use and would be lost.

While the database of the limits fails, and on Postgres until `migrate` creates `rwfw_rate_limits`, the
two limits by email refuse rather than let guesses through uncounted: the login page shows "Sign-in is
temporarily unavailable. Try again in a moment.", and a JSON request gets a 503 with `Retry-After: 1`.
The other four count in the memory of each instance.

**Changing them.** `limits.rates.<name>` in the config takes `enabled`, `limit`, `period_secs` and
`burst`, and changes only what it names. A new `limit` without a `burst` moves the burst with it.

```yaml
limits:
  rates:
    "auth.login.ip": { limit: 60 }
    auth:
      register:
        ip: { limit: 50 }          # the same as "auth.register.ip": { limit: 50 }
```

From the environment, `RWFW__LIMITS__RATES__AUTH__LOGIN__IP__LIMIT=60`; to turn one off,
`RWFW__LIMITS__RATES__AUTH__LOGIN__IP__ENABLED=false`. A limit that is off lets everything through. A
name in `limits.rates` that no code declares stops the boot, so a typo does not go unnoticed. Turn the
limits by email off only where something in front of the app limits sign-in.

**Many people behind one address.** A school or an office behind one NAT, a mobile carrier's CGNAT and a
company VPN put many people on one public IPv4 address, and they share `auth.login.ip` and
`auth.register.ip`. A class of 30 that signs up at once from one lab gets 10 sign-ups, then one every
90 s; 40 people who sign in at the start of a meeting get 20, then one every 3 s. The limits by email do
not mix them up: one person's wrong passwords never lock a colleague. An IPv6 client counts by its /56
(`limits.ipv6_prefix`), which a provider usually gives one customer, a home or an office. An app whose
people come through shared addresses raises the two limits by address and keeps the ones by email. A
proxy in front of the app that is not a trusted proxy makes every person look like the proxy: see
"Behind a proxy" in [DISTRIBUTION.md](DISTRIBUTION.md).

**What sign-in no longer tells.** An email without an account, and an account without a password (SSO
only), check the password against a fake Argon2 hash with the parameters of `Argon2::default()`. The
three cases do the same work and answer "Invalid email or password", so the time of the answer does not
say which emails have an account. Two differences remain: the query that finds the row or not, which
takes microseconds, below the noise of the network; and an account whose hash was made with other Argon2
parameters, whose check costs what those parameters cost. A failure of the database answers 500, not
"Invalid email or password", and is not an attempt.

The password check runs off the async runtime (`rwfw_core::auth::verify_password_async`), one per CPU at a
time: each check allocates 19 MiB and takes tens of milliseconds, and the fake hash extends that cost to
any email. With more than 4 × CPUs waiting, sign-in answers 503 with `Retry-After: 1` instead of queueing
without end. Code of the app that checks or hashes a password calls `verify_password_async` and
`hash_password_async` the same way.

**What sign-up still tells.** With `email_confirmation: off`, sign-up answers "Email already taken", on
submit and in the live check, so it says whether an email has an account. The limits give that a cost (10
sign-ups per 15 minutes and 60 live checks a minute per address); they do not close it. With the
confirmation on, sign-up answers the same with and without an account and mails the owner instead ("Sign-up
with the confirmation on" below). An app that needs neither turns `auth.registration` off and signs people
up another way, such as an invite.

**`security.rate_limit` is gone** (0.1.0-alpha.23): with `enabled: true` left in the config, the boot
stops; with `enabled: false`, it warns. Remove the block: mod-auth's limits replace it, and another route
gets a limit of its own ([LIMITS.md](LIMITS.md)).

## Who may send a form: `authorize`

A form's input says who may send it, and the struct does not compile without it
([FRONTEND.md](FRONTEND.md), "Forms & validation"):

```rust
#[rwfw_macros::input(authorize = can("blog.posts.create"))]
#[derive(Debug, serde::Deserialize, Validate)]
pub struct CreatePostInput { /* .. */ }
```

| Rule | Who passes |
|---|---|
| `anyone` | anyone, signed in or not (the login and sign-up forms) |
| `authenticated` | a signed-in user |
| `can("permission")` | a signed-in user with the permission; an admin has every one |
| `can_on(Action::X, Type, "param")` | a signed-in user whose role on the resource the route parameter names allows the action ("Authorization by resource" below) |
| `path::to::rule` | your `async fn(&mut Authorize<'_>) -> Result<bool, AppError>` says yes |

The rule runs before the body is read. When it says no, nobody signed in gets the login page (with
`return_to` set to the form's page) or 401 from an API, and a signed-in user gets 403. It is the same
check as `user.can(..)` in a handler, made before the handler runs, so a form route cannot forget it.

Live validation (`data-controller="precognition"` on the form) goes through the same rule: a request it may
not send gets 401 or 403 JSON before the body is read.

**`check`, next to `authorize`.** A rule about the values that needs the database goes in
`check = path::to::fn`, an `async fn(&Input, &mut Authorize<'_>) -> Result<(), AppError>` that runs after
the validation, on submit and live. The sign-up form checks "Email already taken" there
([FRONTEND.md](FRONTEND.md), "Rules that need the app: `check`"). Like the submit, the live check tells
whoever asks whether an email has an account. mod-auth limits both by address, the live check in a limit
of its own (`auth.register.check.ip`), so a person who fixes fields does not use up the sign-ups
("Rate limits on sign-in, sign-up and SSO" above).

## Authorization by resource

A role on a project, on a vault, on an organization, besides the global roles and permissions above. The
code declares the roles, the actions and which role may do which. The database keeps only who has which
role, in the app's own table (or in the framework's). The same rule answers in the handler, the
`#[input]`, the channel, the socket, the job and the template, and the framework writes the SQL filter of
a list from the same declaration. The demo's `/demo/projects` (`crates/modules/demo/src/projects.rs`)
is a whole example.

The global `admin` role does not pass a check by resource, unless the type says so (`admin_passes`).
`user.can("..")` stays as it was.

### Declaring

The roles and the actions are enums with the derives `authz::Role` and `authz::Action`. The database keeps
the role's name in `snake_case`, or the one of `#[authz(name = "..")]`.

```rust
use rwfw_core::authz::{self, Denied, Load, Memberships, Parent, Policy, Resource, Who};
use rwfw_core::sql::{Sql, sql};

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Role)]
pub enum ProjectRole { Manager, Author, Developer, Viewer }

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Action)]
pub enum ProjectAction { View, Comment, Publish, Manage }

impl Resource for Project {
    const KIND: &'static str = "project"; // unique in the app
    const TABLE: &'static str = "projects";
    type Id = Uuid; // or i32, i64, String
    fn id(&self) -> Uuid { self.id }
}

impl Policy for Project {
    type Root = Self; // the type that keeps the memberships
    type Role = ProjectRole;
    type Action = ProjectAction;
    const VIEW: ProjectAction = ProjectAction::View; // whoever may not do this gets a 404

    fn allows(role: ProjectRole, action: ProjectAction) -> bool {
        use {ProjectAction::*, ProjectRole::*};
        match action {
            View => true,
            Comment => role != Viewer,
            Publish => matches!(role, Manager | Author),
            Manage => role == Manager,
        }
    }

    // Only restricts, once the role allowed. No database.
    fn refine(&self, _: &Who<ProjectRole>, action: ProjectAction) -> Result<(), Denied> {
        if self.archived && action != ProjectAction::View {
            return Err(Denied::conflict("project_archived", "The project is archived."));
        }
        Ok(())
    }

    // The SQL half of `refine`, for the lists.
    fn refine_sql(_: &Who<ProjectRole>, action: ProjectAction, alias: &'static str) -> Option<Sql> {
        (action != ProjectAction::View).then(|| sql!("NOT {alias:raw}.archived"))
    }
}

// What the checks by id need.
impl Load for Project {
    async fn load(db: &impl ConnectionTrait, id: Uuid) -> Result<Option<Project>, AppError> {
        // SELECT the row
    }
}
```

`allows(role, VIEW)` must hold wherever `allows(role, other)` does: the boot refuses otherwise. The
`refine` of `VIEW` runs before the one of any other action, and the `refine_sql` of `VIEW` joins the filter
of the others, so what `refine` hides takes no action. In the filter `who.roles()` comes empty: a cut that
depends on the role goes in the `allows` of a child type, not in `refine_sql`.

The sentence of a `Denied` goes to the user as it is, on the error page, in the JSON and in `access.why`. An app
with more than one language takes it from its catalog, in the language of the request:
`i18n::current().map_or_else(|| "..".into(), |locale| locale.t(i18n::key!("app.project_archived")))`. The
fallback is for a check with no current locale: in a job, a command or a socket's call
([I18N.md](I18N.md#outside-a-request)). A `Denied` without a sentence says in `access.why` what a missing
role says, so give one to every `Denied` that cuts an action the page shows. On the error page, the title and
the text above the sentence are `errors.<code>.title` and `.text` of the app's catalog, else the ones of the
status ([I18N.md](I18N.md#error-pages)).

A child has a policy of its own and reads the roles on its parent:

```rust
impl Policy for Prototype {
    type Root = Project;
    type Role = ProjectRole;
    type Action = PrototypeAction;
    const VIEW: PrototypeAction = PrototypeAction::View;
    const PARENT: Option<Parent> = Some(Parent::of::<Project>("project_id")); // the child's column

    fn allows(role: ProjectRole, action: PrototypeAction) -> bool { .. } // a role may not see the draft
}
```

The chain may have any height and ends at `Root`. A child's `refine` sees only what its `load` read: to cut
by a state of the parent, `load` joins it, and `refine_sql` uses a subquery.

The memberships are declared where the app is built. A module cannot do it by itself, so a module gives the
app a function, as `mod_demo::projects::resources` does:

```rust
RwfwApp::new(config)
    .resource::<Project>(
        Memberships::table("project_roles")
            .resource("project_id").user("user_id").role("role")
            .groups("group_id", Memberships::groups("group_members", "group_id", "user_id"))
            .active("status", &["active"])
            .until("expires_at")
            .inherit::<Org, _>("org_id", |role| {
                matches!(role, OrgRole::Owner).then_some(ProjectRole::Manager)
            }),
    )
    .resource::<Prototype>(Memberships::root())  // the root's memberships
    .resource::<Vault>(Memberships::framework()) // the table rwfw_memberships
```

- A person's roles are the union of their rows, their groups' rows and the inherited ones. A row with the
  user and the group `NULL` never matches. A role name the code does not know gives nothing, with a warning.
- `.active(..)` and `.until(..)` count in every query: the check, the filter, the inheritance and
  `member::<R>()`. A table with several types of resource adds `.kind("resource_type", "project")`.
- `.until(..)` takes rows whose column is `NULL` or in the future. **On SQLite the column must hold the
  format of `rwfw_core::sql::now_iso()`** (RFC 3339 with milliseconds and `+00:00`), because it compares as
  text: write it with `Sql::time(..)`. On Postgres it is a `TIMESTAMPTZ`.
- `.inherit` goes one level.
- The boot checks, after the migrations, that the tables and columns exist and their types fit, and warns on
  Postgres about a missing index on the user or resource column. Run `migrate` before starting the app.

### Checking

`Authz` comes from the handler's extractor, `auth.authz()` in an `#[input]`'s rule, `listen.authz()` in a
channel's, `call.authz().await?` in a socket's route and `ctx.authz().await?` in a job. Every method takes
the connection: the request's `ScopedDb`, or the transaction already open.

```rust
async fn publish(authz: Authz, db: ScopedDb, Path(id): Path<Uuid>) -> Result<Redirect, AppError> {
    let project = authz.find::<Project>(&db, id, ProjectAction::Publish).await?;
    // ...
}
```

| Method | Does |
|---|---|
| `find::<P>(&db, id, action)` | loads and checks; the way to check by id |
| `require_id::<P>(&db, id, action)` | the same, without the resource |
| `require(&db, &resource, action)` | checks a resource already loaded |
| `can(&db, &resource, action)` | `bool`; a failed query is `false` |
| `can_many::<P>(&db, &ids, action)` | the ids that pass by role; it does not run `refine` |
| `roles(&db, &resource)` | the union of the roles |

The answers:

- who may not `VIEW` gets **404**, the same as for a row that does not exist;
- who sees and may not act gets **403**;
- who has the role and was stopped by `refine` gets its `Denied`, with its status, code and sentence;
- nobody signed in gets the login page (with `return_to` on a `GET`) or 401 from an API.

Where the global admin passes an action (`Policy::admin_passes`), it passes `VIEW` too, or the boot refuses.

The roles are read once per root in a request. `authz.fresh()` reads without that cache: lock the row first,
then `authz.fresh().require(&tx, ..)`. A write made with it still clears the cache of the request.

**Check the resource you act on.** A route such as `/projects/{project}/prototypes/{prototype}` that checks
`{project}` and then writes `{prototype}` lets anyone with a project act on the prototype of another one
(an IDOR). Check the child: `authz.find::<Prototype>(&db, prototype, ..)`, or
`can_on(.., Prototype, "prototype")`. The child climbs its own chain, not the route's.

### The points that check

- **`#[input]`:** `authorize = can_on(ProjectAction::Comment, Project, "project")` reads the route parameter
  `project` and runs `require_id`, with the `refine`. A parameter that is missing or does not parse is a 404.
- **Channel:** `channels.channel("projects.{id}", rules::can_on::<Project>(ProjectAction::View, "id"))`.
  `.tenant("param")` gives the check the tenant a channel parameter names; without it a table with
  row-level security shows no row, and the channel denies. It is not cached, so a revoke counts at the next
  opening. It never says "cannot say now": a query that fails, or the page's rules past their 5 s, denies
  ([STREAMS.md](STREAMS.md#channels-and-rules)).
- **Socket:** `call.authz().await?`, at each call.
- **Job:** `ctx.authz().await?` checks with the roles of the moment. A refusal is a permanent failure.
- **Tenant:** `scope::from_path::<Uuid>("org_id").member::<Org>()` (or `from_header`) asks for a role that
  may `VIEW` the tenant's resource.
- **Template:** `authz.access(&db, &resource)` gives `{ roles, can, why }`, and `access_many(&db, &rows)`
  the same for each row of a table. The template only decides what to show: the barrier is the handler's
  check. For an action the role does not allow, `why` has the framework's sentence, `rwfw.authz.no_permission` in
  the catalog.

```jinja
{% if access.can.publish %}<button>Publish</button>{% else %}<span>{{ access.why.publish }}</span>{% endif %}
```

`access_many` and `roles_many` take one query for every 500 rows, and one more for a child type, to climb
to the roots.

### Listing

`authz.filter::<P>(alias, action)` is a condition in parentheses for the app's own query, with the groups,
the inheritance, the chain of parents and the `refine_sql`. `alias` is the name of the type's table in the
query. Nobody signed in gets `1=0`.

```rust
let visible = authz.filter::<Project>("p", ProjectAction::View);
let rows = sql!("SELECT p.* FROM projects p WHERE {visible} ORDER BY p.name").all(&db).await?;
```

### Granting

With the app's own table, write it as always and then tell the framework, so open pages check again:

```rust
authz.changed(&tx, Change::User(user_id)).await?;   // or Change::group(group_id)
```

`Change::group` tells the people who are in the group at that moment, so it is for a role given to the group
or taken from it. When someone leaves the group, tell them with `Change::User`: the group's list no longer has
them, and their open pages would keep the access until the next periodic check (`streams.recheck_secs`).

With `Memberships::framework()`, `authz.grant(&db, user, &vault, VaultRole::Member)` and `authz.revoke(..)`
write the row and tell the open pages, and say whether anything changed. The row keeps the resource's tenant
(`Resource::tenant`), never the request's. `authz.forget(&db, &vault)` removes the rows of a deleted
resource and revokes its API tokens: call it after the `DELETE`, in the same transaction. On SQLite the notice is not atomic with the write.

- **Give the tenant on every type of the chain.** A check reads the memberships of the tenant the checked
  resource gives. A child whose root is in the framework's table, or a type that inherits from one that is,
  returns the same tenant in its own `Resource::tenant`. Without it the checks of the child find no role and
  answer 404, and the type that inherits loses only the inherited roles, while `filter` still lists those rows:
  `assert_filter_matches_in`, with a user who has nothing but an inherited role, shows it.
- **Delete the memberships with the resource.** The children of a deleted resource keep its roles while its
  memberships are there: use `forget` for the framework's table, and a foreign key or a `DELETE` for the
  app's.

### Forgetting to check

`.verify_authorized()` on a `Router<AppState>` (`use rwfw_core::authz::VerifyAuthorized`) covers the routes
added **before** it:

```rust
Router::new()
    .route("/projects/{id}", get(show))
    .verify_authorized()
```

`find`, `require`, `require_id`, `can`, `can_many`, `filter`, `skip("reason")` and an `#[input]` with
`anyone`, `can(..)` or `can_on(..)` count as a check. `roles`, `access` and `authenticated` do not. An
answer that checked nothing is a 500 under `TestApp`; elsewhere it is an `error!` of target `rwfw::authz`,
or also a 500 with:

```yaml
authz:
  verify: enforce
```

That 500 does not name the route, which is in the log: a browser gets the error page and JSON gets the code
`internal`.

A refusal (status 400 and above, the login redirect), a 101, a 304, a `HEAD`, an `OPTIONS`, the answer of a
live validation and the framework's own routes are not a forgetting. A public route inside the group says
why: `authz.skip("the public page")`. It holds on a router of `RwfwApp::host` too.

### Testing

With the `testing` feature, `TestApp` and `rwfw_core::authz::testing`:

```rust
// The framework's table. For the app's own, insert the row.
app.grant(ana.id, &vault, VaultRole::Admin).await;

// The filter lists exactly what `find` lets through, row by row: it catches a `refine`
// without its `refine_sql`.
assert_filter_matches::<Project>(&app, &[ana.id, ben.id], ProjectAction::Publish).await;
// With a tenant: for a type with `Resource::tenant`, for a child of one, or to compare what that
// scope sees.
assert_filter_matches_in::<Vault>(&app, tenant, &[ana.id], VaultAction::Edit).await;
```

`matrix::<P>()` gives the role × action table with the names, for a snapshot: a renamed variant breaks the
test, as it would break the rows in the database.

### Commands

```bash
rwfw authz roles project <id>                          # who has which role, and from where
rwfw authz grant vault <id> ana@example.com admin      # only Memberships::framework()
rwfw authz revoke vault <id> ana@example.com admin --tenant <tenant>
```

`--tenant` is the resource's tenant in `rwfw_memberships`, empty by default: the command does not read it
from the row. They run inside the app's binary (`__rwfw authz:roles` and the others), which builds the app
to know its types, so `main.rs` uses `rwfw_core::process::run`. On SQLite the notice to open pages does not
leave the command's process.

## Guests

Someone with no account opens one resource by a link in an email: a customer who fills a form, a
companion who sends a document. The app gives a **grant**: a role of the resource's type, on one
resource, for one email, until a date. The guest never becomes a user. The same grant can be tied to an
existing account, which then opens only that resource without signing in ("An account limited to one
resource" below).

Use an account and a role (`authz.grant`, or the app's table) for someone who comes back to many things.
Use a guest for someone who needs one thing for a while.

### Turning it on

```yaml
auth:
  guests: true                  # off by default
  guest_link_ttl: 259200        # seconds a link works: 3600 to 604800
  guest_session_ttl: 604800     # seconds a browser keeps the access: 3600 to 2592000
  guest_links_per_email: 10     # links one address gets in 24 hours: 1 to 1000
  guest_links_per_inviter: 200  # links one invited_by sends in 24 hours: 1 to 100000
  links:
    guest: /open/{token}        # optional: another front. Default /auth/guest/{token}
```

It does not need `password_login`, `login_link` or `invites`. It needs what every mail with a link needs:
a mail transport, `app.url` and a worker on the `mail` queue. It also needs `RWFW_SECRET_KEY`, because
`guests::link` makes its token with it. Only an app that declares development or test (`rwfw dev`, `RWFW_ENV` or `env` in the
config) starts without the key; a server that says nothing does not. Run `migrate` (core
`202612250001`: `rwfw_grants`, `rwfw_grant_links`, `rwfw_guest_sessions`). A value out of its range stops
the boot. `links.guest` follows the rules of the other `auth.links`.

Declare the type as for any authorization by resource (`Resource`, `Policy`, `Load`, `RwfwApp::resource`).
A type that only guests use can register with `Memberships::framework()`.

### Inviting

```rust
use mod_auth::guests::{self, GuestInvite};

let grant = guests::invite(
    &state,
    &tx,
    GuestInvite::new(&quote, QuoteRole::Filler, "ana@example.com")
        .name("Ana")                                  // how the mail greets them
        .title("Quote 42")                            // in the mail, its subject and the link's page
        .expires_at(quote.due_at)                     // required, at most 365 days away
        .opens(format!("/quotes/{}/form", quote.id))  // required: where the link leads
        .invited_by(user.id)                          // for the limit per inviter
        .context(json!({ "host": user.name }))        // for the app's mail template
        .locale("pt-BR"),                             // else the language of the request
)
.await?;
```

- The grant, the link and the mail go in the caller's transaction. A rollback takes all of them.
- `opens` is a path of the app under `.guests()`. The database keeps it in the clear: put no secret in it.
- A resource has one grant that is not revoked for each email. Inviting again keeps its id, changes the
  role, the date and the rest, and sends another link. That is how the app extends the end. When the
  account behind changes, the old grant is revoked and a new one is given.
- The limits count every link, also the ones of a revoked grant. Over them the app gets
  `GuestError::TooManyToEmail` or `TooManyFromInviter`. As an `AppError` they are a 429 with the message
  on `email`, an invalid email is a 422 on `email`, and the other cases are a 500.
- On Postgres an invite holds the email until the transaction ends. A transaction that invites several
  people goes through them in the order of their emails, and invites before it revokes. One that revokes or
  sends again several grants, one by one, goes in the order of their ids. Two transactions in opposite orders
  wait for each other, and Postgres ends one of them.
- A grant needs a type registered with `RwfwApp::resource` and without `PARENT`. In an app with tenants,
  `Resource::tenant` gives one. Else `invite` answers `GuestError::Resource`.

### Marking the routes

A guest exists only on the routes marked with `.guests()` (`use rwfw_core::authz::Guests`). It covers the
routes added before it, as `.verify_authorized()` does:

```rust
Router::new()
    .route("/quotes/{id}/form", get(show).post(fill))
    .guests()
```

On any other route the cookie is not read and the guest is nobody. With `auth.guests` off the mark does
nothing. On a marked route:

- **Every answer to a guest has checked a resource:** `find`, `require`, `require_id`, `actor`, `can`,
  `can_many`, `filter` or `#[input(authorize = can_on(..))]`. `skip`, `anyone`, `can("x")`, `roles` and
  `access` do not count. An answer without a check is a **500**, in production too.
- Every answer to a guest goes out with `Cache-Control: private, no-store`.
- Whoever comes with neither an account nor a cookie goes to `/auth/guest`, not to the login. That page
  says to open the link of the email and has the way to the login. JSON gets the 401.
- Whoever comes with an access past its days goes there too, in place of the 401, 403, 404 or login. The
  page knows whose the access was and offers a new link. A refusal on what another access of the same
  browser, still live, sees goes out as it is.

A handler that takes `CurrentUser` still asks for an account: a guest is sent to the login.

### Who answers: the account or the guest

With an account signed in and a grant in the cookie, each check has **one** actor:

- The account answers when a role of it allows the action. Its `refine` is final: a no from it does not
  pass the question to the grant.
- Where no role of the account allows it, the grant answers.
- Their roles never add up. `filter` lists the account's rows, plus the grant's rows where the account has
  no role for the action. `access.roles` shows the account's roles, or the grant's where the account has
  none.

`authz.actor(&db, &resource, action)` is `require` that says who answered. Write it in the app's record:

```rust
use rwfw_core::authz::Actor;

match authz.actor(&tx, &quote, QuoteAction::Approve).await? {
    Actor::User(id) => { /* the account */ }
    Actor::Guest(guest) => { /* guest.grant, guest.email, guest.name, guest.account */ }
    _ => {}
}
```

`Actor::user_id()` is the signed-in account, or the account behind the grant. `Actor::grant_id()` is the
grant, for a guest.

`authz.principal()` is the account, else `Principal::Guest`, else anonymous. `Principal::user_id()` is
`None` for a guest. In a `refine`, `who.user_id()` gives the account behind the grant when there is one, so
"who wrote it does not approve it" holds through a link too. A guest is never `CurrentUser` nor admin. An
account that has not confirmed its email counts as nobody. Signing out also closes the guest of that
browser.

In a template of a marked route, `guest.email` and `guest.name` are set when the browser has a guest
access, also with an account signed in. `auth.user` is null without an account.

### An account limited to one resource

```rust
GuestInvite::for_account(&project, ProjectRole::Approver, approver_id)
```

The email and the name come from the account. The link opens only this resource and signs nobody in. A
reset of the password, a change of email and its undo close its links and accesses. A deleted account, or
another email, cuts the grant.

**The grant does not follow the roles of the account.** Taking a person out of a project leaves their
grant working. Revoke in the same transaction, after any `guests::invite` of the same person: the invite
locks the account first, as the block does. `guests::revoke_user(&tx, user_id)` ends every grant with
that account behind, on every resource. For one resource only, revoke the ones of `guests::list` with that
`user_id`. A grant given to an email with `GuestInvite::new` has no `user_id`, also when the address has an
account. The other way is to read the account's role again in the handler, with `actor.user_id()`.

### Revoking, listing, sending again

| Function (`mod_auth::guests`) | Does |
|---|---|
| `find(&db, grant_id)` | the grant, revoked or past its date too |
| `list(&db, &resource)` | the grants that are not revoked, past their date too, the oldest first |
| `resend(&state, &tx, grant_id)` | another link to the email of a live grant; the ones before still work |
| `revoke(&tx, grant_id)` | ends it; the next request is refused. The row stays with its id. `false` if it was revoked already |
| `revoke_user(&tx, user_id)` | ends every grant with that account behind; how many |
| `forget(&tx, &resource)` | deletes every grant of the resource, with names and emails |
| `link(ctx, grant_id)` | a link for another mail of the app |

`revoke` takes any grant id. When the id comes from a URL, check that it is in `list` of the resource the
user may manage, as the demo does.

**Call `forget` in the transaction that deletes a resource.** Else the grants stay, and a resource that
reuses the id gets them. Give a resource that takes guests a `Uuid` id.

### Links in the app's own mails

A reminder, or "send your documents", carries a link made in the `context` of the `Mailable`:

```rust
let link = guests::link(ctx, self.grant_id).await?;
Ok(context! { link })   // in the template: {{ absolute_url(link) }}
```

Send that mail to the grant's email and to no one else: whoever opens the link is the guest. The attempts
of one mail give the same link. A grant that ended, or whose account changed, skips the mail. The link
counts among the links of the email in a day but is never refused. In a preview it is an example address.

### Reach

A grant is given on a type **without `PARENT`** and counts on it and on its children. The child's `allows`
and `refine` run for the guest as for anyone.

It does not go up, and it does not go through `.inherit`: a guest of a trip does not get the trip's
participations when those are a root of their own.

A type that needs guests of its own and also takes roles from above is a **root** with `.inherit`.
`.inherit` needs a table of the app (`Memberships::table`), also with no rows in it, and brings only the
direct roles of the type above. Its own children hang from it with `PARENT`.

### What a guest does not use

| Point | Guest, on a marked route |
|---|---|
| Handler with `Authz` (`find`, `require`, `can`, `filter`, `access`) | yes |
| `#[input]` with `can_on` or `anyone` | yes; without the action, 403 |
| `#[input]` with `authenticated` or `can("x")` | no |
| Direct upload | yes: the ticket stays with the guest's email, with the cap of a user |
| `require_auth`, `require_permission`, `CurrentUser` | no |
| Channel, stream, socket | no |
| Job | runs with no person: pass the grant id in the arguments |

**Serve files with `storage`'s `respond`** after the check, not by a signed URL: a signed URL works for
whoever holds it, also after the grant is revoked.

### What the link proves

It proves that someone with access to that message pressed the button. It does not prove who the person
is, and a mail can be forwarded. When the app needs a record of an acceptance (who, when, IP, version of
the text), it writes it at that moment.

The GET of the link shows what it opens and spends nothing, because mail scanners open links. The button
spends it and puts the cookie (`__Host-rwfw_guest`, `rwfw_guest` in development) in that browser. A link
used or late, with the grant alive, offers a new one to the same email, masked. At most 3 links of a grant
are alive by that way. A revoked or expired grant answers 404, as a link that never existed. In JSON a used
link is a **410** `link_used`. A browser open for one email that opens the link of another changes to it.
With another account signed in, the page shows both and the person picks. "Sign out" there ends the app's
session: the one at an SSO provider stays, and the app's own logout ends both.

Each browser keeps up to 20 grants of the same email. The paths under `/auth/guest/` carry the token: keep
them out of the proxy's logs.

### Tenants

The grant keeps the resource's tenant, and the check compares the two. A guest's request has no user in
the scope. The tenant comes from the app's resolver: `member::<R>()` lets a guest in on a marked route, by
a live grant on something of that tenant, and answers 404 elsewhere. An account that is signed in and is no
member of the tenant is not there for that request: `CurrentUser` is empty, and only the grant answers. A
resolver of the app reads `auth.grants()` to find the tenant before it reads a row, lets the guest in with
`Scope::new().tenant(id).guest_only()`, which leaves the account out in the same way, and returns `true` from `ScopeResolver::names_tenant` so that `invite` refuses a
resource without a tenant. The three tables have no RLS, as the other `rwfw_*` tables.

### Testing

```rust
let app = TestApp::builder().config("auth.guests", true) /* .boot(..) */;

let grant = app.guest(&quote, QuoteRole::Filler).await;  // guest@example.com, cookie in the jar
app.get("/quotes/42/form").await.assert_ok();

assert_filter_matches_guest::<Quote>(&app, &[grant], None, QuoteAction::Fill).await;
```

`app.guest` writes the grant and the access, without a mail. `app.guest_as(email, ..)` uses another email.
`rwfw_core::authz::testing::assert_filter_matches_guest` compares the filter and the check for a guest,
with an account signed in when the third argument is `Some`. To test the mail and the button, run
`app.jobs().drain()`, take the link with `app.mail().last_to(email).link_containing("/auth/guest/")` and
`POST` its path.

### The text of the mail

The mail is `auth.guest_invite`. Change its words with the `auth.mail.guest_invite.*` keys of the catalog,
or replace it with `auth/mail/guest_invite.html.j2`, `.txt.j2` and `.subject.txt.j2` under
`crates/app/web/templates/`. The template gets `link`, `works_for` (with `works_for_count` and
`works_for_unit`), `resource_kind`, `title`, `name`, `role`, `context` and `ends_at` (RFC 3339). A name or
a title with the address of a site is left out. The pages are `auth/guest` and `auth/guest_open`.

## API tokens

A program that calls the app with `Authorization: Bearer` is not a session nor a guest. It has a token of
one resource with one role, does only what `Policy::token_passes` frees, and counts only on the routes
marked with `.tokens()`: [API_TOKENS.md](API_TOKENS.md). On those routes `authz.principal()` is
`Principal::Token` and `authz.actor(..)` gives `Actor::Token`.

## SSO buttons and the logout form

Both can end on the identity provider, another site: the SSO start redirects to its login page, and the
logout of an SSO session to its `end_session_endpoint`. Turbo follows redirects with `fetch`, which cannot
reach another origin, so both use a normal browser navigation:

```jinja
<a href="{{ p.loginUrl }}" data-turbo="false">Continue with {{ p.displayName }}</a>

<form method="post" action="/auth/logout" data-turbo="false">
  <input type="hidden" name="_csrf" value="{{ csrf_token }}">
  <button type="submit">Sign out</button>
</form>
```

The default login template and `layouts/app.html.j2` already do this; an app with its own login template
or logout form adds the attribute.

The login and sign-up forms post with `data-turbo="false"` too, for another reason: their pages reload
on a Turbo visit (`turbo-visit-control`), so Turbo would read the errors of a failed sign-in in its fetch
and then load the page again without them. An app's own login or sign-up template keeps the attribute. The SSO start ignores a prefetch (`204`, nothing stored), and the
logout response carries `Cache-Control: no-store`. See "Navigation policy" in `rwfw docs frontend`.
