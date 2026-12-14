# Auth: sessions and sign-in routes

The `auth` module signs people in with email and password, with registration, or through OIDC SSO
([SSO.md](SSO.md)). Every path ends the same way: RWFW creates a session and sets the `rwfw_session`
cookie (`HttpOnly`, `SameSite=Lax`, `Secure` outside development).

## What the database keeps

`auth_sessions.token` stores the SHA-256 of the cookie value, in lowercase hex. The cookie value
itself never reaches the database, so a dump or a leaked backup holds nothing that works as a cookie.

`rwfw_core::auth` hashes for you:

| Function | Takes | Does |
|---|---|---|
| `create_session(db, user_id, ttl, provider, id_token)` | — | stores the hash, returns the token for the cookie |
| `find_current_user(db, token)` | the cookie value | looks the session up by its hash |
| `session_oidc(db, token)` | the cookie value | provider and `id_token` of an SSO session |
| `delete_session(db, token)` | the cookie value | deletes the session (logout) |

An app that writes `auth_sessions` rows itself must store `rwfw_core::auth::session_token_hash(&token)`,
never the token:

```rust
let token = my_token_generator();
let stored = rwfw_core::auth::session_token_hash(&token);
// INSERT INTO auth_sessions (user_id, token, expires_at) VALUES ($1, $2, $3) with `stored` as $2;
// the cookie carries `token`.
```

A row that stores the token in clear text is never found: the cookie goes through the hash before the
lookup.

## Turning sign-in routes off

An app that signs people in some other way (its own login with a second factor, an invite-only
registration) turns off the routes it does not use. All three are on by default:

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
  `ssoProviders`, and hide whatever is off.
- `sso: false` turns the SSO routes off even when `oidc.providers` lists providers.
- Logout (`POST /auth/logout`) stays on.

An `auth:` section that does not parse (for example `session_ttl: "one day"`) logs
`Invalid auth config` and turns all three routes off until it is fixed. A typo must not turn back on a
route the app meant to disable. An app with no `auth:` section gets the defaults.

## Rate limits on sign-in, sign-up and SSO

mod-auth declares six rate limits in its `Module::limits`, on by default. Each counts by its key: a limit
of N per period lets N through at once, then one every period ÷ N. The limits themselves, the client's
address and the config are in [LIMITS.md](LIMITS.md) (`rwfw docs limits`).

| Name | Counts | Default | While its database fails |
|---|---|---|---|
| `auth.login.ip` | every `POST /auth/login` whose form validates, by the client's address | 20 a minute (then one every 3 s) | counts in memory |
| `auth.login.email_ip` | each sign-in attempt, by the email (lowercase) and the address together | 5 per 15 minutes (then one every 3 min) | refuses, 503 |
| `auth.login.email` | each sign-in attempt, by the email (lowercase), from any address | 100 an hour (then one every 36 s) | refuses, 503 |
| `auth.register.ip` | every `POST /auth/register`, forms that fail validation included, by address | 10 per 15 minutes (then one every 90 s) | counts in memory |
| `auth.register.check.ip` | the live check of the sign-up email (`Precognition`), by address | 60 a minute | counts in memory |
| `auth.sso.ip` | the start of `/auth/sso/*`, and a callback with an invalid `state`, by address | 30 a minute | counts in memory |

All six are sensitive: the stored key is an HMAC of the address or the email, keyed from the app's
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

**What sign-up still tells.** Sign-up answers "Email already taken", on submit and in the live check, so
it says whether an email has an account. The limits give that a cost (10 sign-ups per 15 minutes and 60
live checks a minute per address); they do not close it. An app for which that matters turns
`auth.registration` off and signs people up another way, such as an invite.

**`security.rate_limit` is deprecated.** With `enabled: true` it is now the limit `rwfw.security.auth`
(`max_requests` per `window_secs`) on every request to `/auth/*`, pages and live validation included, by
the client's address and shared by the instances, with a JSON 429 and `Retry-After`; the boot warns.
It goes away in 0.1.0-alpha.23. Remove the block: mod-auth's limits replace it, and another route gets a
limit of its own ([LIMITS.md](LIMITS.md)).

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
