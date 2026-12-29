---
name: rwfw-auth
description: "Work on sign-in, registration, sessions, users, roles and permissions, authorization by resource (a role on a project, vault or organization), or SSO/OIDC in an RWFW app. Use before touching anything about who the user is or what they may do."
---
<!-- rwfw:generated -->

1. Run `rwfw docs auth` and read the whole guide; it is the version of RWFW this app uses. For an OIDC
   provider, also read `rwfw docs sso`.
2. Rules that matter here:
   - sign-in, sessions and users go through `rwfw_core::auth`; never read or write `auth_sessions` or the
     session cookie yourself;
   - a route that needs a user takes `CurrentUser`; permission checks use `user.can("<permission>")`,
     and a form's input declares who may send it with `#[rwfw_macros::input(authorize = anyone |
     authenticated | can("<permission>") | path::to::rule)]` (section "Who may send a form" of the auth
     guide); a rule that needs the database about the values, such as "email already taken", goes in
     `check = path::to::fn` on the same attribute;
   - a role on a resource (a project, a vault, an organization) is `rwfw_core::authz`, never a query and an
     `if` in the handler (section "Authorization by resource" of the auth guide): declare `Resource`,
     `Policy` and `Load`, register the memberships with `RwfwApp::resource`, check with
     `authz.find::<T>(&db, id, action)` or `#[input(authorize = can_on(..))]`, list with `authz.filter`
     and draw buttons from `authz.access`. Check the resource being written, not the parent in the URL.
     Put `.verify_authorized()` on the group of routes, give each `refine` its `refine_sql`, and test the
     two with `assert_filter_matches`. After writing the app's own membership table, call
     `authz.changed(..)`;
   - OIDC client ids and secrets come from the environment variables the provider names
     (`client_id_env`, `client_secret_env`), never from the YAML files;
   - each organization of the app signing in by its own provider is `auth.org_sso` and `mod_auth::org_sso`
     (section "The sign-in of each organization" of the SSO guide). Check who administers the organization
     before `connect` and `disconnect`, use only `person.tx` in the function of `OnSignIn`, and never confirm a
     domain because the organization says it is theirs: whoever runs the app does it, or a check of the app's;
   - to drop password login, registration or SSO, switch it off in the `auth:` section of
     `config/<env>.yaml` instead of deleting routes;
   - mod-auth limits sign-in, sign-up and the SSO start by itself, with eight rate limits on by default
     (`auth.login.ip`, `auth.login.email_ip`, `auth.login.email`, `auth.register.ip`,
     `auth.register.check.ip`, `auth.sso.ip`, `auth.org_sso.ip`, `auth.org_sso.connect`), guests have four (`auth.guest.*`), and the links by mail
     have fourteen more, four of them of
     the sign-in link and the invite that signs in (`auth.link.ip`, `auth.link.email_ip`, `auth.link.to`,
     `auth.link.open`). Change or turn one off in `limits.rates.<name>` of the
     config (section "Rate limits on sign-in, sign-up and SSO" of the auth guide); never write a sign-in
     limiter of the app's own, and never turn on the deprecated `security.rate_limit`. Behind a proxy
     with a public address, the app needs `server.trusted_proxies`, or every person shares the proxy's
     address (the `rwfw-limits` skill);
   - code of the app that checks or hashes a password calls `rwfw_core::auth::verify_password_async` or
     `hash_password_async`, never the Argon2 functions on the async runtime;
   - password reset, invites, the sign-in link, the confirmation of the email and its change come from
     mod-auth, turned on in `auth:` (`password_reset`, `invites`, `login_link`,
     `email_confirmation: off | optional | required`, `email_change`; section "Links by mail" of the auth
     guide). They need a mail transport, `app.url`, `RWFW_SECRET_KEY` in production and a worker on the
     `mail` queue. Never write a reset, a sign-in link or a confirmation flow of the app's own: an account
     the app makes for someone goes through `mod_auth::accounts::create_without_password` and
     `mod_auth::links::send_invite` (or `send_invite_from`, to say who invites);
   - `login_link` (off by default, `login_link_ttl` 900 seconds) does not need `password_login`; an
     account that signs in only by SSO does not enter by it, and an account with a password and an
     unconfirmed email has to type it or replace it. With `invites` and without `password_login`, the
     invite signs in (`/auth/invite/{token}`). Handle `LinkError::TooMany`: the fourth invite of an account
     in 24 hours is refused. An app's copy of `auth/login` keeps the `loginLink` link. The desktop shell
     turns `login_link` off with `with_override`, as the other mails;
   - a way in of the app's own creates the session with `mod_auth::entry::enter(&state, &txn, user_id,
     Method::Other("name"))` and `entry::signed_in`, not with `rwfw_core::auth::create_session`.
     `CurrentUser::auth_method` and `authenticated_at` (both `Option`) say how and when the session
     started;
   - a sensitive action (money, access, deleting) takes `rwfw_core::auth::Confirmed` in its handler: the
     person says again that it is them, on `/auth/confirm`, and comes back. In a page with a form of many
     fields, take it in the GET too, since a refused form comes back empty. Never write a "confirm your
     password" page of the app's own;
   - the code of an authenticator app after the sign-in is `auth.second_factor` (off by default; read
     `rwfw docs second-factor`), with `required_roles`. It covers every way in, the app's own included: never
     write a TOTP check of the app's own. Someone who lost the phone and the recovery codes is let in with
     `rwfw auth reset-second-factor`, or `mod_auth::second_factor::reset` on an admin page that takes
     `Confirmed`;
   - closing someone's account (fraud, a charge, a person who left) is `mod_auth::accounts::block`, in a
     transaction, with who does it and why, and `accounts::unblock` lets them back. It covers every door, the
     app's own included: never add an `active` column checked at the login. It checks only the last admin, so the
     handler checks who may block whom and takes `Confirmed`. By hand, `rwfw auth block` and `rwfw auth unblock`;
   - someone without an account who opens one resource is a guest (`auth.guests`, off by default; section
     "Guests" of the auth guide): `mod_auth::guests::invite` gives the grant and mails the link, and only
     the routes marked with `.guests()` see it. Each of those checks a resource, or the answer is a 500.
     Never write a magic link or an access token of the app's own for this. A grant does not follow the
     roles of the account: call `guests::revoke_user` (or `revoke`) in the transaction that takes the
     person out, and `guests::forget` in the one that deletes the resource;
   - a program that calls the app with a key (an agent, MCP, an SDK) uses `rwfw_core::api_tokens`
     (`api_tokens.enabled`, off by default; read `rwfw docs api-tokens`): free actions one by one with
     `Policy::token_passes`, never one that gives access to others, mark the routes with `.tokens()`, check a
     resource in every answer, and take the tenant and the resource from the token, never from an argument.
     Show a new value only on a `sensitive` page. Never write a table of API keys or a Bearer check of the
     app's own for this;
   - a route that needs a confirmed email takes `rwfw_core::auth::Verified` (not with
     `email_confirmation: off`); a page a user who has not confirmed yet must reach takes `SignedIn`. A
     user the app builds itself (a device token) comes from `rwfw_core::auth::find_user_by_id`, which
     is `None` for a blocked account, at each use of the token, and goes through `admit`; and
     the app refuses its own tokens issued before `credentials_changed_at`. `CurrentUser` is built with
     `CurrentUser::new`;
   - an app's own login template keeps the "Forgot your password?" link (`passwordReset`), and its copy of
     a link page keeps the hidden `_back` and `data-turbo="false"`. The text of a mail changes by a file
     of the same name under `crates/app/web/templates/auth/mail/`;
   - someone stuck without the mail is helped with `rwfw auth send-reset <email>` or `rwfw auth
     confirm-email <email>`, never by setting a password for them;
   - a logout form and an SSO button in the app's own templates carry `data-turbo="false"`, because
     their answer can redirect to the identity provider, which Turbo cannot follow; so do the login and
     sign-up forms, whose pages reload on a Turbo visit (section "SSO buttons and the logout form" of
     the auth guide).
3. Verify: `cargo test --workspace`, then sign in, sign out and hit a protected page under `rwfw dev`. A
   flow that mails is tested through the worker: `app.jobs().run_due()`, then the link from
   `app.mail().last_to(..)` (`rwfw docs testing`).
