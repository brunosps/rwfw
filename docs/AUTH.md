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

- A route that is off answers 404 with no body, the same as a route that does not exist.
- `GET /auth/login` and `GET /auth/register` keep answering, so an app can override their templates
  (`auth/login`, `auth/register`). The default templates get `passwordLogin`, `registration` and
  `ssoProviders`, and hide whatever is off.
- `sso: false` turns the SSO routes off even when `oidc.providers` lists providers.
- Logout (`POST /auth/logout`) stays on.

An `auth:` section that does not parse (for example `session_ttl: "one day"`) logs
`Invalid auth config` and turns all three routes off until it is fixed. A typo must not turn back on a
route the app meant to disable. An app with no `auth:` section gets the defaults.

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
or logout form adds the attribute. The SSO start ignores a prefetch (`204`, nothing stored), and the
logout response carries `Cache-Control: no-store`. See "Navigation policy" in `rwfw docs frontend`.
