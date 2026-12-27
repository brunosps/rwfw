# Two-step sign-in and confirmation

mod-auth can ask for a code from an authenticator app after the password, the link or the SSO provider. Any
app with mod-auth can also ask a person who is already signed in to say again that it is them, right before a
sensitive action. The two work alone or together.

## Turning it on

```yaml
auth:
  second_factor:
    enabled: true             # default false
    required_roles: [admin]   # global roles that have to have one; ["*"] is everybody. Default: none
    issuer: My Shop           # the name in the authenticator. Default: the app's title
  confirm_ttl: 900            # default 900: seconds a confirmation is worth, 60 to 86400
```

1. Run `migrate` (mod-auth `202612260001` and `202612260002`), and turn it on only when no instance of a
   version before 0.1.0-alpha.37 serves: an older one lets people in with the first step alone.
2. Outside development and test, set `RWFW_SECRET_KEY` with 32 characters or more, the same in every
   instance. The secrets of the authenticators are encrypted with a key made from it, and the boot stops
   without it. In development, `rwfw dev` is enough; another way of running the app needs
   `RWFW_ENV=development`.
3. Link the page `/auth/second-factor` from the account page of the app. The person turns it on there.

With `required_roles`, whoever has one of the roles and no second factor goes to the setup on the next page
they open, and nothing else opens before they finish or sign out. A role of the list that the app does not
have asks nothing of anybody, and the boot warns about it.

`enabled: false` lets nobody turn it on and obliges nobody. Whoever has one still gives the code, may be released
by the support, and gets the mails where another feature of mod-auth sends mail.

## What the app does not have to change

A way in of the app stays as it is, by `mod_auth::entry::enter`, by `create_session` or by an INSERT. The session
of an account with a second factor starts **owing the code**, and that is a rule of the session, not of the page
that made it.

**With `required_roles` or `Confirmed`, a way in by `create_session` changes.** Such a session is not a
confirmation, and the setup asks for one: a person without a password in mod-auth would sign in again forever.
Use `mod_auth::entry::enter`, or `rwfw_core::auth::create_session_with` with `confirmed: true`.

| Session | What it opens | In JSON |
|---|---|---|
| owes the code | the page of the code and the sign-out | 403 `second_factor_required` |
| owes the setup (`required_roles`) | the setup, the confirmation and the sign-out | 403 `second_factor_setup_required` |
| of a blocked account, whatever else it owes ([AUTH.md](AUTH.md#blocking-an-account)) | the page of the block and the sign-out | 403 `account_blocked` |
| complete | everything | |

- **Who owes the code is nobody.** `find_current_user`, `CurrentUser`, `Authz`, `#[input]`, streams and
  sockets see a request without a sign-in. It has ten minutes to give the code.
- A browser goes to the page it owes before the route runs, and comes back after. The 403 has the page in
  `details.next`.
- A program with `Authorization` and a guest are not sent anywhere: their own credential decides.
- With the right code the cookie of the session gets a new value.

SQL of the app that reads `auth_sessions` by itself does not follow the rule. Use
`rwfw_core::auth::find_current_user` and then `rwfw_core::auth::admit`.

## The code

- Six digits, SHA-1, 30 seconds: what every authenticator app reads. The code of now, the one before and the
  one after work.
- A code works once, for whatever it is typed. The second time, the answer says it was already used.
- Five attempts in 15 minutes by account and address, and 30 wrong ones a day by account
  ([LIMITS.md](LIMITS.md)). After five wrong codes in a row the person gets a mail: whoever typed them passed
  the first step.
- There are ten recovery codes, shown once, each of which works once. The same field takes them. A recovery
  code does not count in the limit of the day, so the owner gets in while someone else guesses.

What it does not cover: a fake site that passes the password and the code on at once. Only a passkey does.

**Changing `RWFW_SECRET_KEY` stops every authenticator.** The person gets in with a recovery code, turns the
second factor off with another one, and sets it up again. Whoever has no recovery code goes to the support.

## Setting up, changing, turning off

- The setup asks for a confirmation first. The app draws the QR itself, and the secret goes to no service.
- Turning it on, and off, signs the other devices out and gives this session a new value, so a copy of its
  cookie opens nothing. The API tokens of the person stay.
- Turning off and making new recovery codes take a code in the same form. To change the phone, a person turns
  it off and on.
- A new password does not turn it off, or the mailbox alone would get in.
- In an app that confirms emails (`auth.email_confirmation`), a person confirms theirs first. **In one that
  does not**, a stranger who signs up with someone else's address may turn it on, and the owner of the address
  has to ask the support. Turn the confirmation on along with it.
- A new SSO provider is linked to an account with a second factor only from a session that gave the code.
  Whoever comes back from one before that signs in with the usual method first.
- The undo of a change of email takes out a second factor turned on after that change.

## Who lost the phone and the codes

The support takes the second factor out:

```sh
rwfw auth reset-second-factor ana@example.com --by bruno --reason "lost the phone, checked by phone"
```

In a production image without the CLI, use the app's own binary:
`<app> __rwfw auth:reset-second-factor ana@example.com --by .. --reason ..`.

A page of the app does the same. **Checking that the person is who they say is up to the app**, and so is who
may do it:

```rust
use mod_auth::second_factor::{self, Reset};
use rwfw_core::auth::Confirmed;

async fn release(
    admin: Confirmed,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    input: Release,
) -> Result<Redirect, AppError> {
    // ... check that this admin may do it ...
    let txn = state.db.begin().await?;
    let reset = Reset::by(&admin.user().email, &input.reason);
    second_factor::reset(&state, &txn, id, reset)
        .await
        .map_err(|error| AppError::BadRequest(error.to_string()))?;
    txn.commit().await?;
    Ok(Redirect::to("/admin/users"))
}
```

It takes the authenticator and the codes out, signs every device out, stops the personal API tokens, and
mails the person. **The password stops working too**, and the mail has the link to a new one: without that,
whoever found the password out would wait for the support to open the door. An app that sends no link to a new
password (it needs `password_reset` or `invites`) passes `--keep-password`, or `Reset::keep_password()`.

Who did it and why stay in `auth_second_factor_events`, with everything else that happened to the second
factor of an account: `on`, `off`, `codes`, `recovery_used`, `failures`, `released` and `undone`.

## The confirmation before a sensitive action

Put `Confirmed` in the handler. It needs nothing in the config, and works without two-step sign-in:

```rust
use rwfw_core::auth::Confirmed;

async fn refund(confirmed: Confirmed, db: ScopedDb, input: Refund) -> Result<Response, AppError> {
    confirmed.within(5.minutes())?; // optional: less time for this action
    confirmed.spend(&db).await?;    // optional: it is worth this action and no other
    // ...
}
```

- A confirmation is worth `auth.confirm_ttl`, 15 minutes by default. Every sign-in through mod-auth is one:
  whoever has just come in is not asked again. A session the app made with `create_session` is not.
- Without one, a browser goes to `/auth/confirm` and comes back to the page it was on. **Nothing is sent again
  by itself**, and a form comes back empty. For a form with many fields, ask when the page opens: put
  `Confirmed` in the handler of the GET too.
- In JSON, a 403 `confirmation_required`. An API token, a guest and a user the code built get a 403
  `confirmation_unavailable`: they have no session.
- `spend` ends the confirmation. Of two requests at once, one gets it. In the transaction of the action, a
  rollback gives it back.

`/auth/confirm` asks for what the account has: the code, or a recovery code, when it has a second factor; or
the password; or a new sign-in, when only a link or a provider lets the person in. A provider may let them
through without asking anything. Where that is not enough, make the second factor required.

**The session gets a new value**, so a copy of the old cookie does not get the confirmation. The live pages of the
other tabs open their stream again by themselves; a socket opened with the session's cookie closes with 4001,
and its client opens another. `rwfw_core::auth::confirm_session(&db, &token)` does the same for an app with a page
of its own, and gives the value of the new cookie.

## The pages

An app changes one with a template of the same name in `web/templates` ([FRONTEND.md](FRONTEND.md)). They
extend `layouts/auth`.

| Template | Page | Gets |
|---|---|---|
| `auth/second_factor/code` | `/auth/second-factor/code` | `email` (masked), `recovery`, `return_to` |
| `auth/second_factor/setup` | `/auth/second-factor/setup` | `uri`, `secret`, `qr.side`, `qr.path`, `required`, `return_to` |
| `auth/second_factor/codes` | the answer that shows the recovery codes | `codes`, `return_to` |
| `auth/second_factor/index` | `/auth/second-factor` | `on`, `codes_left`, `required`, `recovery` |
| `auth/confirm` | `/auth/confirm` | `asks` (`code`, `password` or `sign_in`), `email`, `recovery`, `return_to` |
| `auth/second_factor/_field` | the field of a code, in the pages above | `recovery`, `errors.one_time_code` |

- The field is `one_time_code`, for a code and for a recovery code. The framework never puts it back in a form.
- `recovery` is there when the address has `?recovery=1`: the field then takes text, with no numeric keypad.
- The form of `/auth/second-factor` sends `action`, `off` or `codes`.
- `qr.path` is the path of the dark squares, in a square of `qr.side`. Leave four of margin around it, dark on
  white, or phones do not read it.
- Keep `data-turbo="false"` and `data-once` in the forms, and the script of `rwfw_asset('once.js')` at the end: a
  second click would lose the page with the recovery codes, or the new cookie of the session.

One mail, `auth.second_factor`, tells the person of all of it. The templates are
`auth/mail/second_factor.{html,txt,subject.txt}`, with `notice`, `title`, `body`, `at`, `link` (to a new
password), `works_for` and `reset`. It goes out in an app that sends mail (`mail.transports`, or a feature of
mod-auth that mails); one that does not has the second factor without the notices.

### JSON

| Request | Answer |
|---|---|
| `POST /auth/second-factor/code` `{"one_time_code"}` | 200 `{"status": "signed_in"}` and the new cookie |
| `GET /auth/second-factor` | 200 `{"on", "codes_left", "required"}` |
| `POST /auth/second-factor` `{"action", "one_time_code"}` | 200 `{"status": "off"}` or `{"recovery_codes": [..]}` |
| `GET /auth/second-factor/setup` | 200 `{"uri", "secret", "qr", "required"}` and the cookie of the proposal |
| `POST /auth/second-factor/setup` `{"one_time_code"}` | 200 `{"recovery_codes": [..]}`, 409 `setup_expired` |
| `GET /auth/confirm` | 200 `{"asks"}` |
| `POST /auth/confirm` `{"one_time_code"}` or `{"password"}` | 200 `{"status": "confirmed"}`, 401 `sign_in_again` |

A wrong code is a 422 in `errors.one_time_code`, and too many are a 429. The answers of the code, the setup, `off`
and the confirmation carry the new cookie of the session, and the old one stops: a client that keeps the cookie by
hand changes it.

## Tests

```rust
let phone = app.second_factor(ana).await;   // turns it on by the pages; call it before sign_in
app.post("/auth/login").form(&[("email", "ana@example.com"), ("password", "..")]).await;
app.post("/auth/second-factor/code").form(&[("one_time_code", phone.code())]).await;

app.sign_in(ana).await;                     // a complete session, confirmed now, whatever the role asks
app.travel(chrono::Duration::minutes(16));  // the confirmation is over
```

`phone.code()` never gives the same code twice: there are two without moving the clock, and `app.travel` of 30
seconds gives another. `phone.recovery()` gives a recovery code.
