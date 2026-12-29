# SSO / OIDC

RWFW supports SSO through OpenID Connect Authorization Code flow with `state`, `nonce`, and PKCE.

## Add a Provider

```bash
rwfw auth sso add keycloak \
  --provider keycloak \
  --issuer-url http://localhost:8081/realms/rwfw \
  --client-id-env KEYCLOAK_CLIENT_ID \
  --client-secret-env KEYCLOAK_CLIENT_SECRET
```

Supported provider presets:

- `oidc`: generic standards-compliant OpenID Connect provider.
- `keycloak`: Keycloak issuer URL, for example `http://localhost:8081/realms/rwfw`.
- `azure-b2c`: Azure AD B2C issuer URL for a user flow or custom policy.

The command updates:

- `config/development.yaml`
- `config/production.yaml`
- `.env.example`

## Runtime Config

SSO provider config lives under `auth.oidc`:

```yaml
auth:
  session_ttl: 86400
  oidc:
    redirect_base_url: "http://localhost:3000"
    providers:
      keycloak:
        provider: "keycloak"
        display_name: "Keycloak"
        issuer_url: "http://localhost:8081/realms/rwfw"
        client_id_env: "KEYCLOAK_CLIENT_ID"
        client_secret_env: "KEYCLOAK_CLIENT_SECRET"
        scopes:
          - openid
          - profile
          - email
        require_verified_email: true
```

Client secrets are not stored in YAML. The runtime reads the env vars named by `client_id_env` and `client_secret_env`.

`auth.sso: false` turns the SSO routes off (404) even with providers listed. The other sign-in routes
have the same kind of switch; see [AUTH.md](AUTH.md#turning-sign-in-routes-off).

With two-step sign-in ([SECOND_FACTOR.md](SECOND_FACTOR.md)), whoever comes back from the provider types the
code of the app too, even when the provider asked for one of its own. A provider the account does not have yet
is linked only from a session that gave the code: before that, the person is sent to sign in the way they do.

**Changing the provider of an app** (another key, or a realm where everyone has a new subject): people link the new
one while the old one still works. Whoever has a second factor, no password and only the old provider has no way
in afterwards but the support (`rwfw auth reset-second-factor`).

## Routes

- `GET /auth/sso/:provider/start`: creates an OIDC state record, sets the `rwfw_sso_state` cookie and
  redirects to the provider.
- `GET /auth/sso/:provider/callback`: checks that the `state` matches the cookie of the browser that
  started the sign-in, validates the callback, links or creates the local user, creates an RWFW session
  cookie, and redirects to `/home`.

The cookie (`HttpOnly`, `SameSite=Lax`, `Path=/auth/sso`, 10 minutes) ties the sign-in to the browser
that started it (0.1.0-alpha.24). Without it, someone could start a sign-in and send the provider's URL
to someone else, whose callback would sign them in to the starter's account, or link their identity to
it. Every callback clears it, and a mismatch counts in `auth.sso.ip`. A sign-in started before the deploy
fails once.

## User Policy

"The provider confirmed" means `email_verified: true` in its answer.

- **A known identity** signs in to its account. When the provider confirmed the email, the email is the
  account's and the account has no password, the account also gets the mark (`email_verified_at`, see
  [AUTH.md](AUTH.md#email-confirmation)): the path of the SSO-only accounts made before 0.1.0-alpha.24.
- **A new identity, no account with the email:** a local user is created, with the mark when the provider
  confirmed the email. The first user receives the `admin` role. An email reserved by the undo of a change
  of email, or used by two accounts, is refused instead.
- **A new identity, an account with the email** (by its canonical form):

  | The account | The provider confirmed | What happens |
  |---|---|---|
  | any | no | refused: "An account already uses this email. Sign in with your usual method." |
  | has the mark | yes | linked |
  | has no password (an invite, or another provider) | yes | linked, and the account gets the mark |
  | has a password and no mark, this browser signed in to it | yes | linked, and the account gets the mark: whoever is there has the password and the provider |
  | has a password and no mark, no such session | yes | refused: "An account already uses this email. Sign in with its password, then use Keycloak again.", with the login's link back to the start; a reset also solves it, because it gives the mark. With `password_login: false`: "Ask an administrator." |
  | any, this browser signed in to it | no | linked, without the mark |
  | has a second factor, and this browser did not give the code | any | refused: "Sign in with its password, then use Keycloak again.", with the link back; "Sign in with your usual method." for an account without a password |

  "This browser signed in to it" is the session of the callback's request, a pending one included, never
  something kept at the start. No password is ever deleted to link an identity.
- When `require_verified_email: true` (the default), a provider that did not confirm the email is refused
  before any of this, unless the identity is known.
- When an account gets the mark, its identities whose provider did not confirm the email are deleted, but
  the one that confirmed it, and its sessions are signed out ([AUTH.md](AUTH.md#sso-and-the-mark)).
- Local email/password login remains enabled.

**Which providers to trust.** The provider's `email_verified` is taken as it comes, so list a provider
only when that claim means the address was proved: Google for its accounts, or a Keycloak realm with
"Verify email" on. A directory whose tenants write their users' emails without proving them (the nOAuth
case of Microsoft Entra) can claim an address that belongs to someone else, and its identity would link to
that person's account. Keep such a provider out of an app with local accounts. A switch per provider is
planned.

`OauthRepository::resolve_or_create_user` is gone (0.1.0-alpha.24): the callback resolves the identity in
`mod_auth::sso::resolve`, in one transaction with the email's key locked.

## The sign-in of each organization

The providers above are the whole app's. In an app with organizations, each of them may bring its own: whoever
works at the Acme clicks "Sign in with your company's account", types the work email and signs in at the Acme's
Google Workspace, Microsoft Entra, Okta or Keycloak. The connections live in the database, and an organization
connects by itself, on a page of the app. Off by default (R36, 0.1.0-alpha.40).

**The rule everything follows: a provider speaks only for the domains someone confirmed for it.** Whoever runs the
Acme's provider makes it say anything, "this is boss@other.com" included. At each sign-in, the domain of the email
has to be one that was confirmed for that connection, or nobody comes in.

### Turning it on

```yaml
auth:
  org_sso: true
  oidc:
    redirect_base_url: "https://app.example.com"   # the app's public address
```

1. Run `migrate` (`202612290001`: `auth_org_connections` and `auth_org_domains`).
2. Unless `RWFW_ENV` (or the key `env`) says `development` or `test`, `RWFW_SECRET_KEY` has 32 characters or more: the
   client secrets are encrypted with it. If it is lost or changed, each organization types its secret again.
3. Say what the app does with whoever arrives. It runs in every sign-in, in its transaction, and the boot stops
   without it:

```rust
use mod_auth::org_sso::{OnSignIn, OrgSignIn};
use rwfw_core::error::AppError;

RwfwApp::new(config).provide(OnSignIn::new(arrived))

/// `false`, or an error, refuses the sign-in, and nothing of it is kept, the new account included.
async fn arrived(person: OrgSignIn<'_>) -> Result<bool, AppError> {
    members::ensure(person.tx, person.org, person.user_id).await?;
    Ok(true)
}
```

`OrgSignIn` has the organization (`org`, as the app gave it to `connect`), `user_id`, `email`, `name`, `created`
(the account was made now) and `claims`, every field of the `id_token`, the groups among them when the provider
sends them. **Use only `person.tx` for the database**: on SQLite there is no other connection to give, and on
Postgres another one would not see the new account. No call to another service there either: the transaction holds
the account.

mod-auth keeps no list of members. An app that does nothing in `arrived` signs people in, and they belong to no
organization.

### Connecting

On a page only whoever administers the organization opens. Who may do it is the app's rule; mod-auth does not
know it:

```rust
use mod_auth::org_sso::{self, Connection};

authz.find::<Org>(&db, id, OrgAction::Manage).await?;
let given = Connection::new(form.name, form.issuer, form.client_id, form.client_secret);
let connection = org_sso::connect(&state, id, given).await?;
// connection.callback_url goes on the page: the organization registers it at its provider.
```

- `connect` reads the provider before writing anything, so it takes no transaction. When the provider cannot be
  read, the answer is only that (`OrgSsoError::Provider`), and the reason is in the log: a page that told it would
  let the network be probed.
- Calling it again changes the name, the client id and the secret. **Another issuer is refused** (`OtherIssuer`):
  `disconnect` first, connect again, and confirm the domains again.
- Ten calls of one organization in ten minutes, and it answers `TooMany` (`auth.org_sso.connect`).
- The field of the secret does not come back to the form after an error, and is not kept: RWFW leaves out any field with
  the word `secret` in its name. One with another name goes in `forms.secret_fields`.
- **`auth.org_sso: false` leaves the connections where they are**, and nobody signs in by them. Meanwhile "Forgot your
  password?" gives their accounts a password, which goes on working after it is on again.
- `org_sso::find(&state, org)` gives the connection without the secret, which no function gives back.
- `org_sso::disconnect(&state, &tx, org)` takes the connection out, with its domains, and ends the sessions that
  came by it. The accounts stay, and one without a password asks for one with "Forgot your password?".
  **Deleting an organization calls it too**, or its domain stays taken and its people go on signing in. In that
  transaction, call `disconnect` before touching the app's own rows: a sign-in under way holds the connection and then
  asks for those rows, and in the other order Postgres ends one of the two.

| Provider | Issuer | Look at |
|---|---|---|
| Google Workspace | `https://accounts.google.com` | the `hd` of the account has to be a confirmed domain too: a personal Google account may use an `@acme.com` address |
| Microsoft Entra | `https://login.microsoftonline.com/<tenant id>/v2.0` | the id of the company's tenant, not `common`; add `email` to the optional claims of the ID token, or nobody comes in |
| Okta | `https://<company>.okta.com` | |
| Keycloak | `https://<host>/realms/<realm>` | |

**The provider has to be the company's alone.** One that signs in everybody by the same issuer (GitLab.com, Slack,
Salesforce, Microsoft's personal accounts) is refused: whoever opens an account there may have an address of the company
in it. The list has the known ones only. Google is the exception, for the `hd`.

The provider's answer has to carry the email. One that says `email_verified: false` is refused; one that does not
say, as Microsoft's, passes, because the domain was confirmed for that provider.

**An app with `form-action` in its `Content-Security-Policy`** has to let the providers' addresses in: the page
sends a form, and the browser applies that rule to the redirect that follows. RWFW's own policy does not have it.

### Confirming a domain

Whoever runs the app confirms, after making sure of two things: **that the domain is the company's, and that the
issuer is the company's provider**. A wrong confirmation gives the accounts of that domain to someone else. Get the
issuer from the company, or from its provider's own page, and type it: do not copy it from the list, where an address
made to look like the right one (`acrne.com`) would pass.

```bash
rwfw auth org-sso list
rwfw auth org-sso confirm-domain 42 acme.com --issuer https://acme.okta.com --by marina@example.com
rwfw auth org-sso remove-domain 42 acme.com --by marina@example.com
```

`--issuer` is the address that was looked at: if the organization has another by now, the command refuses. The
answer says how many accounts already have an email there. When an administrator of the app is one of them, the command
stops: the company's provider would open that account too. `--with-admins` goes ahead.

- A domain is of one organization at a time. `acme.com` does not cover `branch.acme.com`: confirm each.
- `gmail.com`, `outlook.com` and the other domains where anybody opens a mailbox are refused. The list has the
  known ones only.
- `remove-domain` ends the sessions of that domain's people that came by the connection, and their way in by it.

An app with a page for its support, or that checks a DNS record by itself, calls
`org_sso::confirm_domain(&tx, org, domain, issuer, by)` and `org_sso::remove_domain(&state, &tx, org, domain)`.
Never let the organization confirm its own domain without a check.

### Signing in

`/auth/sso` asks for the email, finds the connection by its domain and goes to the provider with the email already
typed there. The login page has the link, and an app's own copy of `auth/login` shows it when `orgSso` is true. It
starts by a form with the CSRF token, never by a link: with a ready link, a customer of the app could put whoever
opened it in an account of theirs.

What follows is the table of "User Policy", with these differences:

- the provider's word on the email counts because of the domain, so a new account has the mark, and one without a
  password gets it;
- the first account of the app does not become `admin`;
- an account whose email left the confirmed domains is not opened by the old identity: whoever has the address at
  the company now gets an account of their own;
- a blocked account gets no new way in, and the app's function is not called.

The password goes on working beside it. The session is of the method `org_sso`, and its logout ends only the session
of the app, not the one at the company. A second factor of the app is asked as in any sign-in.

**Someone who left the company** does not come in by it any more, and a session already open lasts until
`session_ttl`. Taking them out of the organization is for the app.

### The network

The address of the provider comes from a customer, and it is the server that calls it. So, for these providers only:
`https` only, no redirect, no proxy, no address outside the public network (checked at the connection itself, not
before), 10 s and 1 MiB at most. `http://localhost` passes only when `RWFW_ENV` (or the key `env`) says
`development` or `test`. A server that reaches the internet only by a proxy cannot use `org_sso`.

A company whose provider is on a private network goes in `oidc.providers`, which whoever runs the app writes.

`/demo/orgs`, in this repository, is a whole example: `crates/modules/demo/src/companies.rs`.
