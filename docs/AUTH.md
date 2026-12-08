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
whoever asks whether an email has an account. Turn on the `/auth/*` rate limit
(`security.rate_limit.enabled`) if that matters to the app. The limit counts every request to `/auth/*`,
pages and live validation included: one sign-up uses about six of the default ten a minute, more when the
user fixes fields. Raise `security.rate_limit.max_requests`, or take `data-controller="precognition"` off
the app's sign-up template.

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
