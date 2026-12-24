# Mail

Transactional mail for an RWFW app: a receipt, an invite, a password reset. A mail is a type, a Mailable, with
its data, templates and options. `state.mail.send_in(&db, mail)` enqueues it in the sender's transaction, and
the worker renders and sends it through the transports of the config, with failover between them.

- A rollback takes the mail with it: no receipt for an order that does not exist.
- Every mail has a row in the ledger, `rwfw_mails`: who it went to, when, through which transport, and why it
  did not go.
- Each transport has its own deadlines, budget and circuit breaker. A relay that hangs hands the mail to the
  next transport on the first mail, and a mail that may have reached the provider is never handed on.
- The data leave the logs, the job and every error.

```rust
// crates/modules/billing/src/mail.rs
use rwfw_core::mail::{Address, Envelope, MailContext, MailError, Mailable, Value, context, mailable};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub struct Receipt {
    pub to: Address,
    pub order_id: i64,
}

#[mailable(name = "billing.receipt")]
impl Mailable for Receipt {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject("Your receipt")
    }

    async fn context(&self, ctx: &mut MailContext) -> Result<Value, MailError> {
        let Some(order) = orders::find(ctx.db(), self.order_id).await? else {
            return Err(MailError::skip("the order no longer exists"));
        };
        ctx.attach("receipt.pdf", "application/pdf", pdf::receipt(&order)?);
        Ok(context! { order })
    }

    fn preview() -> Self {
        Receipt { to: Address::parse("ana@example.com").unwrap(), order_id: 1 }
    }
}
```

```rust
async fn checkout(State(state): State<AppState>, db: ScopedDb, ..) -> Result<Redirect, AppError> {
    let order = orders::create(&db, ..).await?;
    state.mail.send_in(&db, Receipt { to: order.email.clone(), order_id: order.id }).await?;
    Ok(Redirect::to(..))
}
```

## The Mailable

A Mailable is a type with the mail's data, which go in its job, and an `impl Mailable` marked
`#[mailable(..)]`, the way `#[job]` marks a job.

| method | runs | does |
|---|---|---|
| `envelope(&self)` | at the enqueue and in the worker | recipients, subject, sender and headers, from the value alone |
| `context(&self, ctx)` | in the worker, on each attempt | reads the database, attaches files, and returns the template's context |
| `preview()` | on the dev page and in tests | a sample value |
| `locale(&self)` | at the enqueue and in the worker | the language of the mail, from the value alone; `None` by default |
| `failed(self, ctx, failure)` | when the mail dies | the compensation; nothing by default |

`MailContext` has `state()`, `db()` (the job's `ScopedDb`, with the tenant and the user of whoever enqueued),
`scope()`, `mail_id()`, `attempt()`, `locale()`, `get::<T>()` and `attach(name, mime, bytes)`.

**The worker commits `ctx.db()` when `context` returns**, before it calls a transport: a transaction open
during the SMTP conversation would hold a pooled connection idle in transaction. A write in `context` stays
even when the send fails, and runs again on each attempt. A token for a link belongs in the data, created in
the sender's transaction, not in `context`.

**The errors of `context`:**

- `MailError::skip(reason)` gives up: the ledger keeps `skipped` with the reason, the job completes and
  `failed` does not run. Use it for the order cancelled before its receipt went out;
- `MailError::fatal(reason)` kills the mail at once, with the reason `fatal`, and runs `failed`;
- any other error (`?`, `MailError::msg(..)`) fails the attempt, and the job tries again.

`Value` and `context!` are MiniJinja's, re-exported by `rwfw_core::mail`: a module's crate needs no
`minijinja` nor `anyhow` of its own.

**The keys of `#[mailable]`:**

| key | default | what it is |
|---|---|---|
| `name` | required | the stable name, kept in the job and the ledger: segments of `[a-z0-9_-]` joined by `.`, up to 95 bytes, `<module>.<mail>` by convention. `rwfw.` belongs to the framework |
| `template` | from the name | the template path without the extension |
| `queue` | `"mail"` | the job's queue |
| `sensitive` | `true` | the data leave the logs and the job's row once the mail ends |
| `ledger_subject` | `false` | with `sensitive`, whether the ledger keeps the subject |
| `attempts` | `10` | attempts, as in a job |
| `timeout` | `"5m"` | per attempt: `context`, rendering and transports together |
| `expire` | `"24h"` | a mail not sent within this, counted from its `run_at`, dies with `expired` and runs `failed` |
| `on_uncertain` | `"resend"` | `"resend"` or `"skip"`: what to do when the mail may have been delivered |
| `unscoped` | none | as in `#[job(unscoped = "..")]`: the mail runs without a scope, for the reason given |
| `when` | none | the path to a `fn(&AppConfig) -> bool`: the mail exists in an app only when it returns `true` (["On by the config"](#on-by-the-config-when)) |

**A Mailable is a job type.** `#[mailable]` registers the job `mail:<name>` (`mail:billing.receipt`), with the
options above. So:

- a worker takes only the mails of the Mailables it knows. In a rolling deploy, the mail of a new Mailable
  waits for a worker of the new version instead of dying in an old one. **Deploy the workers before the web**
  when a release brings a Mailable;
- `rwfw jobs list --name mail:billing.receipt` shows the queue of one mail;
- `#[job(name = "mail:..")]` does not compile: the prefix belongs to the Mailables.

**The data change with care**, as a job's arguments do: a new field takes `#[serde(default)]`, a renamed one
`#[serde(alias = "..")]`. A queued mail whose data the new version cannot read waits for a worker that can, up
to 10 times 60 s, then dies without `failed`. A removed Mailable with mails in the queue is an unknown job
name: it waits `jobs.unknown_dead_hours` and dies. In both cases the ledger row becomes `failed` with the reason
`abandoned`. Keep the old name until its queue is empty.

**The size:** the data go in the job, up to `jobs.max_args_bytes` (64 KB). A PDF does not go in the data: its
id does, and `context` builds the attachment.

### On by the config: `when`

A module's mail that only some apps want, such as mod-auth's password reset, names a function of the config
(0.1.0-alpha.24):

```rust
// crates/modules/billing/src/config.rs
use rwfw_core::config::AppConfig;

/// `billing.reminders: true` turns the reminders on.
pub fn reminders_on(config: &AppConfig) -> bool {
    config.module_config::<bool>("billing.reminders").unwrap_or(false)
}
```

```rust
#[mailable(name = "billing.overdue", when = crate::config::reminders_on)]
impl Mailable for Overdue { .. }
```

`when` takes a path, not a closure. The boot calls the function with the app's config, and the answer belongs
to that app: two `TestApp`s with different configs in one test process each see their own. When it returns
`false`, the app does not have the mail:

- no job `mail:<name>` in its worker, and the boot asks no transport, `app.url` or template for it. An app
  whose every Mailable is off boots without `mail.transports`;
- `/__rwfw/mail` does not list it, and `rwfw_tauri::desktop::attach_app` does not count it;
- `send_in` and `send` refuse it with `MailSendError::Off { name }`, before anything else and before any SQL,
  so the sender's transaction is still good. Keep the code that sends the mail behind the same switch; the
  error catches the code that is not;
- the boot still checks its name against every other Mailable and job, on or off: a change of config never
  changes what the boot refuses;
- its mails already in the queue die at the next round of the worker's maintenance, without being sent and
  without waiting `jobs.unknown_dead_hours`: the job becomes `dead` with the reason `off`, the data of a
  `sensitive` mail leave its row, and `failed` does not run. The reconciliation then writes `failed`, with
  the reason `abandoned`, in the ledger.

The boot calls a module's `check` before any `when` ([MODULES.md](MODULES.md)), so the function may trust a
section the `check` validated. `rwfw jobs` and `rwfw schedule` call it without the `check`: return `false`,
never panic, on a section that does not read. It runs a few times at the boot and in the commands; keep it a
read of the config.

## Templates

**The names.** The first segment of the Mailable's name is the module; the rest, with `.` as `/`, is the file
under `mail/`:

| Mailable | templates |
|---|---|
| `billing.receipt` | `billing/mail/receipt.html.j2` and `billing/mail/receipt.txt.j2` |
| `billing.invoice.overdue` | `billing/mail/invoice/overdue.html.j2` and `.txt.j2` |
| `user-billing.receipt` | `user-billing/mail/receipt.html.j2` and `.txt.j2` |

`billing/` is the namespace of the module `billing`: the files live in
`crates/modules/billing/web/templates/mail/`. A Mailable of the app's own crate, outside a module, uses its name
as a path from the app's template root (`app.welcome` → `web/templates/app/mail/welcome.html.j2`).
`#[mailable(template = "..")]` sets another path, without the extension.

A module may compile its templates into its crate (`Module::templates`, [MODULES.md](MODULES.md),
"Templates"), as mod-auth does. The app still changes one with a file of the same name in its template root:
`crates/app/web/templates/auth/mail/password_reset.html.j2` replaces the text of mod-auth's reset mail.

**What exists decides the parts:**

- `.html.j2` and `.txt.j2`: both, as `multipart/alternative`;
- `.html.j2` only: both parts, the text generated from the HTML (links as notes, what has `display: none`
  left out, tables as columns);
- `.txt.j2` only: plain text;
- neither: the boot stops, with the Mailable and both paths it looked for.

`.txt.j2` renders without HTML escaping: `&` stays `&`.

**The layout.** RWFW ships `rwfw/mail/layout.html.j2` (a centred table up to 600 px wide, the app's title on
top, a hidden `preheader` block and a footer) and `rwfw/mail/layout.txt.j2`:

```jinja
{% extends "rwfw/mail/layout.html.j2" %}
{% block preheader %}Your receipt for order {{ order.number }}{% endblock %}
{% block content %}
  <h1>Thanks, {{ order.customer_name }}</h1>
  <p><a class="button" href="{{ absolute_url('/orders/' ~ order.id) }}">See your order</a></p>
{% endblock %}
```

```jinja
{% extends "rwfw/mail/layout.txt.j2" %}
{% block content %}Thanks, {{ order.customer_name }}.

See your order: {{ absolute_url('/orders/' ~ order.id) }}{% endblock %}
```

The app replaces the layout with its own `rwfw/mail/layout.html.j2` in its template root, as it replaces
mod-auth's pages. A mail layout never extends the pages' `layouts/base.html.j2`: that one carries scripts, the
CSRF token and the request's props, which are empty in the worker. Hide the preheader with `display: none`; a
preheader hidden another way (`opacity: 0`, a zero font size) shows in the generated text.

**The template's context** is what `context` returns, plus:

- `app_title` and `app_url`;
- `locale`, the language of the mail; an app in `en` has none unless the Mailable or the request asked;
- `mail`, with `name` and `id`;
- `subject`, the envelope's subject.

A key `context` returns with the same name wins.

**Absolute URLs.** A relative link does not work in a mail. In a mail, `route()` and `asset()` return the whole
URL, and `absolute_url(path)` does the same for any path. The base is the `app_url` of the context, so an app
with a domain per tenant puts its own `app_url` in `context`; otherwise it is the config's `app.url`. In a page,
`route()` and `asset()` stay relative.

`app.url` is required when the binary has a Mailable that is on. The declared development defaults to
`http://localhost:{server.port}`, and the tests to `http://localhost`. A server without `RWFW_ENV` does not send
links to `localhost`: the boot stops.

**A missing variable renders empty**, as in the pages. The dev page and `app.mail().render(..)` show the result.

**The language.** A mail has the first of:

1. `Mailable::locale()`, for a mail to someone whose language the app knows;
2. the locale of the request that enqueued it, stamped on the job (also inside `Locale::scope`);
3. `app.locale`.

`context`, `envelope`, `failed` and the templates run in it, so `t()` and `i18n::current()` speak it
([I18N.md](I18N.md)). A mail to the owner of an address, when somebody else triggered it, should not take
that person's language: `state.default_locale().scope(state.mail.send_in(&db, mail))`.

With `pt-BR`, the worker looks for `receipt.pt-BR.html.j2`, then `receipt.pt.html.j2`, then
`receipt.html.j2`, and the same for `.txt.j2`, each part on its own. So one template with `t()` covers every
language, and a file with the suffix replaces it for one. A tag is normalized first (`pt-br` is `pt-BR`), and
one of the Mailable outside the simple BCP 47 form is ignored with a `warn`. The message gets
`Content-Language`. With `app.locale` unset or `en` and nobody asking for another language, the templates are
looked up without a suffix, as before.

**The subject from a template.** A mail may have `receipt.subject.txt.j2` next to `receipt.html.j2` and
`receipt.txt.j2`. It follows the same language fallback (`receipt.pt-BR.subject.txt.j2`, then
`receipt.pt.subject.txt.j2`, then `receipt.subject.txt.j2`) and gets the same context, with `subject` the
envelope's. When it exists, its text replaces the envelope's subject everywhere: the message, the ledger (still
`<sensitive>` for a sensitive mail), the dev page and `app.mail().render(..)`. It is trimmed and a line break
becomes a space; an empty result, or one over 998 bytes, fails the render with the template's name. It may
use `t()`, as mod-auth's do:

```jinja
{{ t("billing.receipt.subject", number=order.number) }}
```

In the layout and the other parts, `subject` is then this final subject, unless `context` returns a `subject`
of its own. In the `Envelope::subject`, as in the template's, a line break becomes a space and a NUL is
dropped. The template is optional: the boot check asks for the HTML or the text only, and a mail without it
keeps the envelope's subject. An app uses it to change the subject of a module's mail, as it changes its body.

**CSS.** After rendering, the HTML's `<style>` blocks are inlined into `style=""` on each element; media queries
stay in a `<style>`. Nothing remote is fetched: a `<link rel="stylesheet">` leaves the message, and the boot
warns about a mail template that has one.

**The boot checks** that each Mailable that is on has at least one of its two base templates (the language
ones are optional), and that the literal `route('..')` and `asset('..')` in them exist, as it does for the
pages. A missing template stops the boot in every environment.

## Sending

| method | does |
|---|---|
| `state.mail.send_in(&conn, m)` | enqueues in `conn`'s transaction (`ScopedDb`, `ScopedTransaction`, `DatabaseTransaction`, like `enqueue_in`) and writes the ledger row in the same transaction |
| `state.mail.send(m)` | the same, on the pool, without a scope (but a `Delivery`'s) |
| `send_in(&conn, Delivery::new(m).delay(d))` | with `delay`, `run_at`, `scope` or `expire_after`, like an `Enqueue` |

`Delivery::expire_after(d)` replaces the Mailable's `expire` for one mail: still waiting `d` past its time, it
dies without being sent, with the reason `expired`, and `failed` runs. A link that works for an hour is better
not delivered than delivered dead, so mod-auth sends each link with half of its life
(`Delivery::new(reset).expire_after(Duration::from_secs(ttl / 2))`).

Both return the `MailId`, a UUIDv7. On Postgres a rollback takes the job and the ledger row together. On SQLite,
which has no transaction per request, they are two commits unless the sender opens one (`db.begin()`); a
process that dies between them leaves a job without a row, and the worker writes the row.

The scope follows the jobs' rule: `send_in` on a `ScopedDb` carries the tenant; `send` on the pool carries
none. In an app with tenants, send with the request's connection or with `Delivery::scope(..)`.

**The enqueue checks everything before any SQL**, since on Postgres a failed statement aborts the sender's
whole transaction. A `MailSendError` comes back to the sender for:

- the envelope: at least one recipient, at most 50 in all (To, Cc and Bcc), a subject up to 998 bytes, valid
  extra headers;
- the sender: the envelope's, or `mail.from`;
- the data's size, against `jobs.max_args_bytes`;
- the table `rwfw_mails` missing: the boot logs an `error`, and `send_in` refuses without touching the
  sender's transaction;
- a Mailable whose `when` is false in this app: `MailSendError::Off`.

**One recipient per mail.** When one of several recipients is refused, the mail still goes to the others and
the refusal goes to the ledger; but a copy for audit is clearer as a mail of its own, with its own row, retry
and `failed`.

**The worker, on each attempt:**

1. reads the ledger row. `sent` completes the job without sending (an earlier attempt sent and did not
   complete). `skipped`, `uncertain`, `failed` and `cancelled` complete without sending, with a `warn`.
   `sending` is an earlier attempt that passed the point of no return without writing its outcome: it follows
   `on_uncertain`;
2. builds the envelope and applies `redirect_to` and `allow_domains`;
3. reads the budgets of the transports, without taking a slot. When all of them are paused or have their
   circuit open, the job waits for the shortest pause without spending an attempt and without running
   `context`;
4. runs `context`, commits, renders, inlines the CSS, builds the text, and encodes the MIME message;
5. tries the transports, in the order of `mail.send_by` (after an uncertain send, the uncertain transport
   first);
6. writes the outcome to the ledger, and completes, retries, waits or dies.

**The queue `mail`** has its own loop and slots in the worker: `jobs.queues: { mail: 2 }` (without the entry,
`jobs.concurrency`). A burst of mail does not take the `default` queue's slots. Match the slots to the
concurrency of the transport's budget.

## The message

```rust
Envelope::to(address)                       // the first recipient
    .also_to(other)                         // more recipients
    .cc(address)
    .bcc(address)
    .subject("Your receipt")
    .from(Address::named("Billing", "billing@example.com")?)   // else mail.from
    .reply_to(address)                      // else mail.reply_to
    .header("Feedback-ID", "receipt:billing")
```

**`Address`** is an address with an optional name, checked when built: `Address::parse("Ana <ana@example.com>")`
or `Address::named(name, email)`. In the data it is `{"name": .., "email": ..}`, which comes back the same with
commas, quotes, accents or `<>` in the name. The domain goes to its ASCII form: `ana@açaí.com.br` is sent as
`ana@xn--aa-4iaz.com.br`. A local part outside ASCII (`joão@..`) would need SMTPUTF8 and is refused. So is a
domain without a dot (`ana@localhost`).

**The subject's** line breaks become spaces: a subject often carries user input.

**The headers RWFW writes:**

- `Message-ID: <{mail_id}@{domain of From}>`, the same on every attempt (it is born at the enqueue);
- `Date`, of the attempt;
- `From`, `To`, `Cc`, `Reply-To`, `Subject`; `Bcc` never goes in a header, only in the SMTP envelope;
- `MIME-Version` and the parts' headers;
- `Content-Language`, with the locale;
- `Auto-Submitted: auto-generated`, so auto-replies do not answer.

**Extra headers** (`.header(name, value)`): the name is `[A-Za-z0-9-]` and is none of the above nor a
transport's (`Bcc`, `Sender`, `Return-Path`, `Received`, `DKIM-Signature`, `Content-*`, `Resent-*`); the value
has no CR nor LF. Anything else fails the enqueue.

**The parts** are quoted-printable or base64, never 8-bit, and the envelope is ASCII: sending needs neither
`8BITMIME` nor `SMTPUTF8`. Attachments make it `multipart/mixed`.

**Attachments:** `ctx.attach(name, mime, bytes)` in `context`. Over `mail.max_attachments_mb` (10) in all, the
mail dies with `too_large` without retrying, since the next attempt would build the same. The message size is
measured after encoding (base64 adds about 37%): SES refuses over 40 MB without calling the API; an SMTP server
refuses with a 552.

## Transports

```yaml
mail:
  from: "Example <noreply@example.com>"
  transports:
    relay:
      driver: smtp
      host: smtp.example.com
      port: 587
      tls: starttls
      username: apikey
      password_env: SMTP_PASSWORD
    ses:
      driver: ses
      region: us-east-1
  send_by: [relay, ses]
```

A transport has a name (one segment of `[a-z0-9_]`) and a `driver`. `send_by` is the failover order; with one
transport, it is the default. Each transport's keys are checked by its driver: an unknown key stops the boot
with its path.

### `smtp`

One connection per mail, ending with `QUIT`, with a deadline on each step.

| key | default | what it is |
|---|---|---|
| `host` | required | |
| `port` | 587 with `starttls`, 465 with `tls`, 25 with `none` | |
| `tls` | `starttls` | `starttls`: the server must offer STARTTLS, or the send fails (never plain text); `tls`: implicit TLS; `none`: no TLS |
| `username`, `password_env` | none | `password_env` names the environment variable with the password; the password never goes in the config |
| `timeout_secs` | 15 | STARTTLS and AUTH; twice that for the connection, TLS, greeting and EHLO, and again for `MAIL`, `RCPT` and `DATA` together |
| `final_timeout_secs` | 120 | the answer to the final dot, which says whether the server took the message |
| `hello_name` | the domain of `mail.from` | the EHLO name, never the container's hostname |

- The answer to the final dot has a long deadline: the server runs its filters there, and an expired deadline
  is uncertain, which may become a second copy.
- An attempt starts a call only when the time left of the job's `timeout` covers the call's worst case (with
  the defaults, 225 s plus 1 s per MB). Otherwise the attempt ends before it, as a failure.
- `tls: none` with a `username` stops the boot, unless the host is the loopback.
- The roles that run the worker (`worker`, `all`) check at boot that the `password_env` variable is set; `web`
  does not, so the secret need not be there.
- Certificates: the `webpki-roots`, built in. A relay with a private CA is not supported yet.
- `starttls` is the default because the relays apps use document 587 first; `tls` covers 465.

### `ses`

Amazon SES, through the API v2 with the raw message, signed with SigV4. It needs the feature `ses` of
rwfw-core (`rwfw-core = { .., features = ["ses"] }`); without it, a `driver: ses` stops the boot.

| key | default | what it is |
|---|---|---|
| `region` | required | |
| `access_key_id_env`, `secret_access_key_env` | `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` | the names of the variables with the credentials |
| `configuration_set` | none | the `ConfigurationSetName` |
| `endpoint` | `https://email.{region}.amazonaws.com` | `https`, but on the loopback |
| `timeout_secs` | 15 | the connection and the answer; sending the request gets 1 s more per MB |

The credentials come only from the variables, read once. A temporary credential (`AWS_SESSION_TOKEN`) expires
in hours and is not taken; the AWS chain (profile, instance role) is not read.

### `log`

Writes an `info` with the Mailable, the id and the number of recipients. Only in the declared development does
it also write the recipients, the subject and the text, at `debug`. A `{ driver: log }` in `send_by` sends
nothing, on purpose.

### `memory`

Keeps the messages in the process. Under the test harness every transport is a `memory` (see Tests).

### A transport of the app

```rust
use rwfw_core::mail::{Accepted, OutgoingMessage, Transport, TransportError};

#[async_trait::async_trait]
impl Transport for StalwartJmap {
    async fn send(&self, message: &OutgoingMessage) -> Result<Accepted, TransportError> {
        let id = self.submit(message.raw(), message.sender(), message.recipients()).await
            .map_err(|e| TransportError::Down(e.to_string()))?;
        Ok(Accepted::new().provider_id(id))
    }
}

RwfwApp::new(config).mail_transport("stalwart", Arc::new(StalwartJmap::new(..)))
```

```yaml
mail:
  transports:
    stalwart: { driver: app }
```

`OutgoingMessage` has `raw()` (the MIME bytes), `sender()` and `recipients()` (the SMTP envelope),
`message_id()`, `mail_id()` and `mailable()`. `Accepted` takes the provider's id and the recipients it refused
while it took the others. The `TransportError` says the class (next section). The worker writes `sending`
before it calls `send`, since it cannot know where the transport's point of no return is.

### Without `mail:` in the config

- in the declared development, one `log` transport;
- in the tests, one `memory` transport, named `memory`;
- anywhere else, with a Mailable that is on, the boot stops with the names of the mails, up to four of them:
  `mail has no transport: auth.password_reset and auth.email_confirmation send mail; set mail.transports or
  turn them off (a transport with driver: log keeps the mails off the network)`. That includes the
  development by lack of config: a production server without `RWFW_ENV` does not send its mail to the log.

## Failover

The worker tries the transports until one takes the mail. Each failure has a class:

| class | means | the worker |
|---|---|---|
| **not taken** | the provider certainly did not keep the message | goes to the next transport |
| **asked to wait** | the provider limited the rate or the quota | pauses that transport's budget and goes to the next |
| **deferred** | refused for now, for this message (mailbox full, greylisting) | fails the attempt; the next starts from `send_by` again |
| **uncertain** | it may have kept it | never goes to the next: applies `on_uncertain` |
| **refused recipients** | the addresses do not exist | drops them; with none left, the mail dies with `rejected` |
| **refused message** | this transport does not take this message (size, content) | goes to the next; refused by every transport of `send_by`, the mail dies with `rejected` or `too_large` |

When no transport takes the mail, the attempt fails and spends an attempt, with each transport's error. Two
exceptions: when every transport only asked to wait or was refused by its own budget, the job waits for the
shortest of them without spending an attempt; and when every transport of `send_by` was called and refused the
message, the mail dies. A transport skipped by its budget refused nothing, so then the attempt fails as usual.

**SMTP, by step.** RWFW drives the conversation, so it knows where each failure happened:

- a quota (`5.4.5`, or a text about a quota or a sending limit, as Google's `550 5.4.5 Daily user sending limit
  exceeded` and Office 365's `SubmissionQuotaExceededException`) is *asked to wait*, for 15 minutes, at any
  step;
- a rate (421, or a 4xx with `4.7.0`, `4.7.1` or `4.7.28` and a text about a rate) is *asked to wait*;
- connection, TLS, greeting, EHLO, STARTTLS and AUTH failures are *not taken*, and count for the circuit;
- a 5xx to `MAIL FROM` is *not taken*, with an `error` in the log: the sender is refused (an unverified domain);
- each `RCPT TO` has its answer: `5.1.1` and the like, or 550, 551 or 553 without an extended code, are
  *refused recipients*; a 4xx, a 552 or `5.2.2` are *deferred*; another 5xx (relaying denied) is *not taken*.
  The mail goes on when each recipient was accepted or refused and at least one was accepted;
- a failure while the body is sent, before the final dot, is *not taken*;
- the answer to the final dot: 250 is taken; 552 or `5.3.4` is *refused message* (size); 554, `5.6.x` or
  `5.7.x` is *refused message* (content); another 4xx or 5xx is *not taken*; **no answer** (the deadline, a
  dropped connection) is **uncertain**.

The only uncertain case is a missing answer after the final dot started. Any answer means the server did not
take the message, and without the final dot it has no message to take.

**SES:** 200 is taken (its `MessageId` goes to the ledger). A daily quota is *asked to wait* for 10 minutes; a
throttle (429, `TooManyRequestsException`, `ThrottlingException`, "Maximum sending rate exceeded") is *asked to
wait*. `MessageRejected` with "not verified" is *not taken*; any other `MessageRejected` is *refused message*;
413 or a message over 40 MB is *refused message* (size). Credentials, a paused or suspended account and other
4xx are *not taken*; 503 is *not taken*; 500, 502, 504 and other 5xx are **uncertain**, since a gateway that
timed out may have passed the request on; so is a network error after the whole request went out.

**A transport of the app** returns its class: `Down(reason)` (not taken, the transport at fault: counts for the
circuit), `NotTaken(reason)` (not taken, about this message), `Throttled { retry_after, reason }`,
`Deferred(reason)`, `Uncertain(reason)`, `RefusedRecipients(addresses)` or `RefusedMessage { reason, too_large }`.

## Budgets

Each named transport has the outbound budget `rwfw.mail.<name>` (see `rwfw docs limits`):

- `.concurrency(4)`: up to 4 sends at once through the transport, across every instance;
- `.lease(5 min)`: the slot of a process that died comes back after this;
- `.circuit(5, 1 min, 30 s)`: five failures in a minute pause the transport for 30 s, then a probe;
- no rate: a provider that limits says so, and the pause comes from it. Set one when the provider has a known
  rate: `limits.budgets: { rwfw.mail.ses: { rate: 14, period_secs: 1 } }`.

The circuit counts a sick transport (the connection, TLS, a deadline, credentials, a refused sender), never the
server's answer about one message: five unknown addresses in a batch do not open a healthy relay's circuit.
Since each SMTP step has its own deadline, the failover does not wait for the circuit: a relay that hangs is
*not taken* on the first mail.

**When the budget refuses:**

- **concurrency or rate:** the worker waits up to 30 s in the process for a slot, then the job waits for the
  same transport without spending an attempt. A burst does not leak to the backup transport, which has another
  DKIM, reputation and cost;
- **a pause or an open circuit:** *not taken*, and on to the next transport;
- **every transport paused or open:** the job waits for the shortest, without spending an attempt, up to the
  Mailable's `expire`;
- **the database down:** the attempt fails, as any error.

The weight is 1 per message, not per recipient.

## The ledger

One row per mail in `rwfw_mails`, written at the enqueue in the sender's transaction:

| column | what it is |
|---|---|
| `id` | the `MailId` |
| `mailable` | the name |
| `tenant_id` | the enqueue's tenant, `''` without one |
| `job_id` | the job `mail:<name>` |
| `message_id` | the Message-ID |
| `sender` | the From |
| `recipients` | the enqueue's recipients, `{"to": [..], "cc": [..], "bcc": [..]}` |
| `sent_to` | the recipients the transport took, after `redirect_to`, `allow_domains` and refusals |
| `subject` | the subject, or `<sensitive>` |
| `state` | `queued`, `sending`, `sent`, `failed`, `uncertain`, `skipped` or `cancelled` |
| `reason` | why a final state is not `sent`: `attempts`, `rejected`, `too_large`, `fatal`, `expired`, `uncertain`, `lost`, `skip`, `cancelled`, `abandoned` |
| `transport` | the transport of the last call |
| `uncertain_on` | the transport left uncertain, until the mail ends |
| `provider_id` | the provider's id (SES's `MessageId`, the SMTP 250's text) |
| `attempts` | the calls that passed the point of no return |
| `last_error` | the last error, with the provider's whole text and the refused recipients |
| `created_at`, `sent_at`, `updated_at` | |

**The point of no return.** `sending` is written as close as possible to the moment the message leaves, so a
`sending` found later means "it may have gone", and nothing else: in SMTP, after the 354 of `DATA` and before
the body; in SES, just before the request; in a transport of the app, before `send`. A failure before that
point leaves `queued`, and the next attempt sends with no doubt.

A worker that froze, came back and got the 250 writes `sent` even when another attempt took the row; the
other one finds `sent` and stops. Once a transport took the mail, the worker never returns an error that
retries: if the database does not come back, the job completes anyway, with an `error` that has the `MailId`
and the `provider_id`.

**Uncertain, or `sending` at the start of an attempt.** Both mean the message may have gone. The Mailable
decides:

- `on_uncertain = "resend"` (the default): the row goes back to `queued` with `uncertain_on`, and the attempt
  fails. The next one starts with that transport; if it certainly does not take the new copy, the mail goes on
  to the next transport. The recipient may get two copies: through SMTP with the same Message-ID, which some
  providers merge; through SES with different ids. A `warn` records the possible duplicate;
- `on_uncertain = "skip"`: the row becomes `uncertain`, the job ends dead without sending, and `failed` runs
  with `maybe_delivered()`. For what must not go twice: a one-time code the second copy would void, a charge.

**Reconciliation.** Some ends of a job pass through neither the worker nor the hook: `rwfw jobs cancel`, or a
death without hook (data that do not decode, a name that became unknown). The worker's maintenance finds, in
batches, the `queued` and `sending` rows whose job is cancelled, dead or gone, and writes `cancelled`,
`uncertain` (the row was `sending`, or `queued` with `uncertain_on`) or `failed`, with the reason `abandoned`. A
dead job whose hook is still pending is left to the hook.

**Retention.** The same maintenance deletes, in batches, the final rows whose `updated_at` is older than
`mail.keep_days` (30). It counts from the last change: a mail scheduled 45 days ahead does not vanish right
after it goes out. The addresses are personal data: the ledger is not a permanent history. Raise `keep_days`
when you need longer, or keep your own proof of delivery. Database backups keep the ledger past its retention.

The table has no row-level security: the worker reads across tenants, as with `rwfw_jobs`. Run one app per
database, as the jobs already require.

## `failed`

```rust
async fn failed(self, ctx: &MailContext, failure: MailFailure) -> Result<(), MailError> {
    if !failure.maybe_delivered() {
        codes::give_back_quota(ctx.db(), &self.to).await?;
    }
    Ok(())
}
```

- It runs when the mail dies, through the jobs' dead hook: also when the job died by its deadline, with the
  process stopped in the middle.
- The hook reads the ledger first and writes the final state in its own transaction (`ctx.db()`), which
  commits together with what `failed` writes:
  - `sent`: the mail went out and the job died afterwards. Nothing is written and `failed` does not run;
  - `sending`, `uncertain_on` set, or `uncertain` (the `skip`): `uncertain`, and `maybe_delivered()` is true;
  - the rest: `failed`.
- `MailFailure` has `reason()` (`FailReason::Attempts`, `Rejected`, `TooLarge`, `Fatal`, `Expired`, `Uncertain`
  or `Lost`), `maybe_delivered()`, `error()` (already scrubbed) and `attempt()`.
- **Mark, do not undo, when the mail may have arrived.** An invite the guest received cannot be cancelled under
  them.
- A `failed` that fails is retried, by the dead hook's rules; one that dies only logs. The hook runs at least
  once: make `failed` idempotent, or write only through `ctx.db()`.
- **A mail sent from inside a `failed`** is marked, and its own `failed` does not run if it dies (only an
  `error` in the log): a notice to an admin whose address is refused does not loop.
- It does not run for `skipped`, nor when an unknown name or unreadable data killed the job: there is no value
  to call it with. The reconciliation writes the ledger then.

## Personal data

- **The data** are `sensitive` by default: never in the logs nor in `rwfw jobs`, and they leave the job's row
  when the mail is sent, cancelled or dies (after `failed`). `#[mailable(sensitive = false)]` keeps them, for a
  mail with nothing personal that you want to retry by hand.
- **Every error of a mail's job is scrubbed** before it reaches the job's `last_error` and the retry `warn`:
  the transport's (`550 5.1.1 <ana@example.com>: user unknown`), `context`'s, the rendering's, the data's
  decoding and a panic's text. Each envelope address, its local part and its display name become `<address>`,
  as does anything that looks like an address. The provider's whole text goes only to the ledger's
  `last_error`, which leaves with the row.
- **The log** of each send has the Mailable, the `MailId`, the transport, the attempt and the provider's id;
  never the addresses nor the subject, which may carry a name or a code.
- **The ledger** keeps the addresses in clear, for support to find a mail, and deletes them after
  `keep_days`. The subject of a `sensitive` Mailable is kept as `<sensitive>`, since a one-time code often goes
  in the subject; `#[mailable(ledger_subject = true)]` keeps it.
- **The secrets** come only from environment variables, by name: no config key holds them.
- RWFW adds `lettre=error` to the log filter, unless the app's `log.level` mentions `lettre`: lettre's `tracing`
  feature, if another crate turns it on, would log the `AUTH` line.

## Staging: `redirect_to`, `allow_domains` and `deliver`

```yaml
mail:
  redirect_to: "qa@example.com"
  allow_domains: [example.com, "*.example.org"]
```

- **`redirect_to`** replaces every recipient (To, Cc and Bcc) with this address, in the envelope and the
  headers: `To` becomes the `redirect_to`; `Cc` and `Reply-To` leave. QA's "reply all" does not reach a
  customer. With `mail.redirect_header: true`, the original To and Cc (never Bcc) go in `X-Rwfw-Original-To`;
  without it, only the ledger keeps them.
- **`allow_domains`** drops the recipients outside these domains. The whole domain is compared, in lower case,
  after Punycode: `example.com` matches neither `evilexample.com` nor `mail.example.com`, and `*.example.org`
  matches the subdomains. With no recipient left, the mail becomes `skipped`, with an `info`, and the job
  completes.
- With both, `redirect_to` wins, with a `warn` at boot.
- Both apply in the worker, when the mail is sent: a config change applies to what is queued.

**The safety net.** Outside `production` and the tests, a transport that delivers for real (`smtp` outside the
loopback, `ses`, `app`) in `send_by` needs `redirect_to`, `allow_domains` or `mail.deliver: true`; without
them, the boot stops. A staging with a copy of the production database and the real relay's credentials would
send the reminders to real customers: `deliver: true` makes whoever wants that write it down.

## Development

**The declared development.** The environment is `development` also when nothing sets it, and a production
server without `RWFW_ENV` would be in it. What shows data or prints mail works only in the **declared**
development: the config's `env:` or `RWFW_ENV` (also from a `.env`) says `development`. `rwfw dev` sets
`RWFW_ENV`.

**Mailpit.** `rwfw new app` (Postgres) adds Mailpit to `compose.dev.yaml` and points `config/development.yaml`
at it:

```yaml
mail:
  from: "My App <noreply@example.com>"
  transports:
    mailpit: { driver: smtp, host: localhost, port: 1025, tls: none }
```

Its web UI is on <http://localhost:8025>. To change Mailpit's ports (two apps on one machine), set
`RWFW_MAILPIT_SMTP_PORT` and `RWFW_MAILPIT_UI_PORT` for compose, and
`RWFW__MAIL__TRANSPORTS__MAILPIT__PORT` for the app: they go together. A SQLite app has no compose, and its
mail goes to the `log` transport.

**`/__rwfw/mail`** lists each Mailable that is on (name, type, templates found, languages, `sensitive`).
`/__rwfw/mail/{name}` builds the `preview()` value, runs `context` in a transaction that always rolls back,
and shows the subject, headers, size, text, and the HTML in a sandboxed `<iframe>`. `?locale=pt-BR` renders a
language. A `context` that fails (the preview's order is not in the database) shows the error: `preview()` may
carry in its data what `context` needs. "Send to the dev transport" enqueues the preview; it shows only when
the first transport of `send_by` does not deliver for real (`log`, `memory`, or `smtp` on the loopback, as
Mailpit).

The page answers only in the declared development (and under the test harness) and to a client on the
loopback; a request with `Forwarded` or `X-Forwarded-For` that the trusted proxies did not resolve is refused
too. Anything else gets 404: a staging declared as `development` for its error pages does not show previews
of real data to the network.

**`rwfw mail send-test --to ana@example.com [--transport relay]`** sends a fixed test message straight
through a transport, without the queue, the ledger or the budget, and prints the class of the result: it
checks host, port, TLS and credentials before the first real mail. It takes the first transport of `send_by`
without `--transport`. It works for `smtp`, `ses` and `log`; `app` (which lives only in the app's `RwfwApp`)
and `memory` (which would end with the command) are refused.

## Configuration

```yaml
app:
  url: https://app.example.com      # required with a Mailable on, outside the declared development and tests
mail:
  from: "Example <noreply@example.com>"
  reply_to: "support@example.com"   # optional
  transports: { .. }
  send_by: [relay, ses]             # the order; default: the only transport
  keep_days: 30
  max_attachments_mb: 10
  redirect_to: ~
  redirect_header: false
  allow_domains: []
  deliver: false
jobs:
  queues: { mail: 2 }               # the mail queue's slots in each worker
limits:
  budgets:
    rwfw.mail.relay: { concurrency: 8 }
```

- Everything has a default, and the section is optional, but for the transport outside the declared
  development and the tests.
- The boot reads the section in every app, with or without a Mailable: an unknown key stops it, with its
  path.
- From the environment: `RWFW__MAIL__TRANSPORTS__RELAY__HOST=..`, `RWFW__MAIL__SEND_BY=relay,ses`,
  `RWFW__MAIL__ALLOW_DOMAINS=a.com,b.com`. A number from the environment (a port) is read from its text.
- The boot checks: `send_by` names transports that exist; a known `driver`; `tls: none` with a password
  outside the loopback; the password variable in the worker's roles; `ses` with its feature and an `https`
  endpoint; a valid `from`; `app.url`; the safety net.

**Run the migration before the version serves.** Without `rwfw_mails`, the boot logs an `error` and every
`send_in` and mail job refuses.

## Commands

| command | does |
|---|---|
| `rwfw mail list [--state S] [--to E] [--mailable N] [--tenant T] [--since 1h] [--limit N]` | the ledger's rows, newest first (50 by default) |
| `rwfw mail show <id>` | one row, with its `last_error` and its job |
| `rwfw mail retry <id> [--force]` | a `failed` or `uncertain` mail back to the queue |
| `rwfw mail send-test --to E [--transport T]` | a test message straight through a transport |

`retry` finds the row's job and runs `jobs:retry` on it. A `jobs:retry` of a `mail:` job, by this command or
by `rwfw jobs retry`, also puts the ledger row back to `queued` (clearing `uncertain_on`). It works only while
the data are still in the job's row, that is, for a Mailable with `sensitive = false`. With the data gone,
the jobs refuse and the command says why. A Mailable with a `failed` needs `--force`: its compensation already ran
and does not come back, so the retry sends a mail about something the app may have undone.

A queued mail is cancelled with `rwfw jobs cancel <job_id>` (`show` gives the job); the reconciliation then
writes `cancelled` in the ledger.

## `/health` and logs

`/health` has `"mail": {"transports": ["relay", "ses"], "overdue": 0}`: `overdue` counts the mails whose job
was due more than 15 minutes ago and that have not gone out. Each transport's pause and circuit show in the
`budgets` section, under `rwfw.mail.*`. The worker's maintenance writes a `warn` while `overdue` is above zero,
with the paused transports: a long wait without spending attempts (the relay's password changed, an open
circuit) is not silent.

The logs: an `info` for each mail taken; a `warn` for each failure, with its class and the scrubbed error; a
`warn` for an uncertain send and for a `sending` found without outcome; an `error` when a mail dies, when the
sender is refused and when `sent` cannot be written.

## Tests

Under the test harness every transport of the config becomes a `memory` with the same name, so the names,
`send_by`, the budgets and `fail_next` by name keep working, and no test sends real mail because of a
`mail.transports` in `default.yaml` or a variable in CI. Without `mail:`, there is one `memory` named
`memory`, without a budget.

```rust
#[rwfw_macros::test]
async fn checkout_sends_the_receipt(app: TestApp) {
    app.post("/checkout").form(&input).await.assert_redirect("/orders/1");

    app.mail().assert_queued::<Receipt>(|m| m.to.email() == "ana@example.com").await;
    app.jobs().run_due().await;

    let mail = app.mail().last_to("ana@example.com");
    assert_eq!(mail.subject(), "Your receipt");
    assert!(mail.text().contains("Thanks, Ana"));
    assert_eq!(mail.attachments()[0].name(), "receipt.pdf");
    let link = mail.link_containing("/orders/").unwrap();
}
```

| method | does |
|---|---|
| `assert_queued::<T>(pred).await` | a mail of `T` waits in the queue (its row is `queued`) and its data pass `pred`. A sensitive mail's data leave the job once sent: check before `run_due()` |
| `assert_not_queued::<T>().await` | no mail of `T` was enqueued, in any state |
| `assert_sent::<T>(pred)`, `assert_not_sent::<T>()`, `assert_nothing_sent()` | through the `memory` transports |
| `sent()` | the messages sent, in order |
| `last_to(email)` | the last one to the address; panics without one |
| `render(value).await` | renders without sending: `context` (rolled back), the templates and the message |
| `fail_next(MailFault::NotTaken)` | the next send through the first transport fails with that class: `Down`, `NotTaken`, `Throttled(d)`, `Deferred`, `Uncertain`, `RefusedRecipients`, `RefusedMessage`, `TooLarge` |
| `transport(name)` | one transport, for its `fail_next`, `sent()` and `clear()` |
| `ledger(id).await` | the ledger's row |
| `handle()` | the app's `Mail`, as `state.mail` |

`SentMail` has `mailable()`, `mail_id()`, `message_id()`, `from()`, `to()`, `cc()`, `bcc()`, `reply_to()`,
`subject()`, `html()`, `text()`, `header(name)`, `attachments()`, `raw()`, `transport()`,
`envelope_recipients()` and `link_containing(fragment)`.

- The real templates are used: a missing template stops the test's boot, as in production.
- A mail that a job sends, as mod-auth's links (the request enqueues `auth.link_request`, which enqueues the
  mail), takes two passes: `run_due()` runs the job, `assert_queued` checks the mail, and a second
  `run_due()` sends it. The recipe is in [TESTING.md](TESTING.md), "A link from a mail a job sends".
- A Mailable whose `when` is false in the test's config is refused with `MailSendError::Off`: turn its feature
  on with `TestApp::builder().config(..)`.
- `app.url` is `http://localhost`.
- `app.travel(..)` applies to the ledger, the `expire` and the budgets.
- A failover test declares two transports in the test's config and uses
  `app.mail().transport("primary").fail_next(..)`; the named `memory` transports have budgets, so the test sees
  the pause and the circuit.
- With `another_instance`, each instance has its own mailbox: a mail shows in the `app.mail()` of the instance
  whose `run_due()` sent it.

## Rules of thumb

- Create a link's token in the sender's transaction and pass it in the data; never in `context`, which runs
  again on each attempt.
- One recipient per mail. An audit copy goes as a mail of its own.
- A short `expire` for a code that expires: a sign-in code that arrives an hour late is worse than none. For
  a link with a life of its own, `Delivery::new(m).expire_after(..)` shorter than the link.
- A module's mail that only some apps want takes `when`: an app with the feature off then needs no
  transport, `app.url` or worker for it.
- `on_uncertain = "skip"` for what must not arrive twice; `failed` then knows from `maybe_delivered()`.
- Deploy the workers before the web when a release brings a Mailable, or its mail waits for them.
- One app per database.
- DKIM is the relay's or SES's (Easy DKIM): RWFW does not sign.
