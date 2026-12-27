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
