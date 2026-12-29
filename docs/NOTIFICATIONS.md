# Notifications

Tell a user that something happened, in the app's bell and by mail, from the same code. A notification is a
type with `#[notification]`: it says which channels it goes through and what each one shows.
`state.notify.send_in(&db, to, notification)` writes the bell's rows and enqueues the mail in the sender's
transaction, and the worker sends the mail through `rwfw docs mail`.

- A rollback takes the notification with it: no "your order shipped" for an order that was not saved.
- The bell, `<x-bell />` in the layout, is live: every open tab of the user reloads it, without refreshing the
  page.
- A user turns a notification off per channel; a `mandatory` one (security, a failed payment) always goes.
- An app writes a channel of its own (a push, the team's chat) with the `Channel` trait.

```rust
// crates/modules/shop/src/notifications.rs
use rwfw_core::notification;
use rwfw_core::notifications::{
    DatabaseMessage, MailMessage, MailOut, MailTo, Notification, Recipient, Via,
};
use rwfw_macros::route;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub struct OrderShipped {
    pub order_id: i64,
    pub number: String,
}

#[notification(name = "shop.order_shipped")]
impl Notification for OrderShipped {
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new().database().mail()
    }

    fn to_database(&self, _to: &Recipient) -> DatabaseMessage {
        DatabaseMessage::new(format!("Order {} shipped", self.number))
            .url(route!("/shop/orders/{id}", id = self.order_id))
    }

    fn to_mail(&self, to: &MailTo) -> MailOut {
        MailOut::message(
            MailMessage::new(format!("Your order {} has shipped", self.number))
                .greeting(format!("Hello {},", to.name().unwrap_or("there")))
                .line("It arrives within 5 working days.")
                .action("See the order", route!("/shop/orders/{id}", id = self.order_id)),
        )
    }
}
```

The handler that ships the order tells the customer in the same transaction:

```rust
state.notify.send_in(&db, Recipient::user(order.user_id), OrderShipped { order_id, number }).await?;
```

## What a send does

`send_in` checks everything that can refuse before any SQL, then writes in one block on the sender's
connection (a savepoint of its transaction on Postgres):

1. **The opt-out.** One query reads the users' switches for this notification. A channel a user turned off is
   left out for that user, unless the notification is `mandatory`.
2. **The bell.** A row in `rwfw_notifications` for each user whose `via` has `database`.
3. **The queue.** A job `notification:<name>` for each recipient and channel outside the database (the mail and
   the app's channels).
4. **The live notice.** A message on the user's channel `rwfw.notifications.{user}`. On Postgres it leaves at the
   sender's commit, and every open tab of the user reloads its bell.

Without a commit there is no row, no job and no notice. The mail leaves later, from the worker: the job checks
the opt-out again, finds the address and hands the mail to `state.mail.send_in`, which keeps the ledger, the
transports, the failover and staging.

`send_in` returns `Sent { id, off, stored, queued, opted_out }`. `id` is the delivery's id (a UUIDv7), the same
in its rows and jobs; `opted_out` lists each recipient and channel the switches took out. `state.notify.send(to,
n)` is the same on the pool, for code with no transaction; it has no tenant.

**On SQLite through a `ScopedDb`** there is no request transaction: the block is atomic in itself, not with what
the handler wrote before. Call `send_in` last.

## The notification

```rust
#[notification(name = "billing.payment_failed", mandatory, queue = "billing_alerts", attempts = 8)]
impl Notification for PaymentFailed { .. }
```

- **The name** is stable, `<module>.<notification>`, segments of `[a-z0-9_]`, up to 87 bytes. The rows, the
  switches and the jobs keep it. Two types with one name stop the boot.
- **`via`** is required. It decides the channels from the value and the recipient alone, with no database and
  no clock: the channels are decided at the send and travel in the job. What can change before the worker runs
  (the order was cancelled) goes in `should_send`.
- **`to_database` and `to_mail`** are optional. `Via::database()` and `Via::mail()` only compile for a type that
  has the method: `` `PaymentFailed` has no `to_mail`: write it in its `impl Notification` ``.
- **`should_send(&self, to, ctx)`** is the last check in the worker, before each channel outside the database. It
  reads through `ctx.db()`; `false` skips the channel (`skipped: should_send`).
- **The data** travel in the job, serialized once at the send, up to 8 KB. As with events: ids rather than
  personal data, and `#[serde(default)]` on a new field, for the jobs already in the queue.

| Option | Default | What |
|---|---|---|
| `mandatory` | off | the switches do nothing; `set_preference` refuses it |
| `queue` | `notifications` | the queue of its jobs |
| `attempts` | 5 | of its jobs |
| `backoff`, `timeout` | the jobs' | of its jobs |
| `sensitive` | `true` | the recipient leaves the logs and the job's row once the job ends; `sensitive = false` keeps it |
| `unscoped = "why"` | | sent from where there is no tenant |
| `when = path` | | `fn(&AppConfig) -> bool`: off, the notification does nothing |
| `renamed_from = "old.name"` | | see [Renaming](#renaming) |

**`when` off** turns the whole notification off: `send_in` does nothing and returns `Sent { off: true, .. }`. It
is not an error, since turning a notice off must not undo the fact. `catalog()` leaves it out and
`set_preference` refuses its name.

The queue `notifications` comes with the first notification. `jobs.queues: { notifications: 2 }` gives it slots
of its own; an urgent notification takes its own queue (`queue = "security"`).

## The recipient

```rust
Recipient::user(id)                          // a user of the core: CurrentUser.id
Recipient::user(id).locale("pt-BR")
Recipient::user(id).mail_to(old_address)     // the mail goes to the address of the moment
Recipient::email(address)                    // no account: the channels outside the database only
Recipient::email(address).locale("pt-BR")
```

- **A user** is the `Uuid` of `auth_users`. The worker reads the address there when the mail leaves.
- **`mail_to`** fixes the address at the send: "your password was changed" and "your e-mail was changed" go to the
  address of the moment, not to the one the worker would read later, which may be the intruder's. The job uses it
  as it is, without checking the confirmation.
- **An address** (`mail::Address`) is someone without an account. A `via` with `database` skips the bell for it,
  without an error.
- **The language** of a notification is the recipient's `locale(..)`, else the sender's (its request, or its
  `Locale::scope`), else `app.locale`. The core keeps none per user. `to_database`, `should_send`, `to_mail` and the
  app's channels run in it, and the mail takes it, so `i18n::current()` is the locale to translate with
  ([I18N.md](I18N.md)). `Recipient::language()` and `MailTo::locale()` have only what `locale(..)` set.
- `send_in` takes one recipient or an iterator of them, up to `notifications.max_recipients` (1000). Past that,
  send in batches from a job of the app. The same user twice gets it once; two addresses equal in lower case get
  it once.

## The bell's row: `DatabaseMessage`

```rust
DatabaseMessage::new("Order 1042 shipped")     // the title; cut at 200 characters with "…"
    .body("It arrives within 5 working days.")  // cut at 1000
    .url(route!("/shop/orders/{id}", id = 7))   // a path of the app
    .data(json!({ "order_id": 7 }))             // up to 4 KB, for a template of the app
    .about(format!("auth.user:{author}"))       // whom it speaks of: forget_about
```

- **The text is ready**, in the recipient's language. A row does not depend on a template or on code that
  changes later: a notification of six months ago shows what it showed.
- **The `url` is a path of the app**, checked as the flash's `back` is: visible ASCII, no `//`, no `/\`, no
  scheme. Anything else refuses the send (`NotifyError::InvalidMessage`), since opening the notification
  redirects to it. An empty title refuses too.
- **`data` is input a template does not trust.** A link from it goes through the `local_path` filter:
  `{{ n.data.link | local_path }}` is `#` when it is not a path of the app.

The tables (`rwfw migrate`, with the core's migration `202612220001_create_rwfw_notifications`):

- `rwfw_notifications`: one row per user and send, with `delivery_id`, `user_id`, `tenant_id` (the sender's
  scope, `''` without one), `notification`, `title`, `body`, `url`, `data`, `about`, `created_at` and `read_at`.
- `rwfw_notification_marks`: one row per user, with the marks of "seen up to" and "read up to".
- `rwfw_notification_prefs`: the switches.

They have no row-level security: a sender writes rows of other users, and every read of the core filters by
`user_id`. On SQLite their UUIDs are text with hyphens: an SQL of the app binds `id.to_string()`, since a `Uuid`
bound as it is becomes a BLOB and finds nothing.

## The mail

The job `notification:<name>`:

1. checks the opt-out again (whoever turned the mail off after the send gets nothing: `skipped: opted_out`);
2. runs `should_send`;
3. finds the address: the one fixed by `mail_to`, or the user's in `auth_users`. Without the user: `skipped:
   no_user`. With the account blocked: `skipped: blocked`. With `auth.email_confirmation: required` and an
   unconfirmed address: `skipped: unconfirmed`;
4. calls `to_mail(&MailTo)` and hands the mail to `state.mail.send_in`, in the job's transaction and tenant.

`MailTo` gives `address()`, `name()`, `user_id()` and `locale()`. `to_mail` returns one of two:

- **`MailOut::message(MailMessage)`**: the framework's plain mail, with a subject, a greeting, lines, a button and
  a closing:

  ```rust
  MailMessage::new("Your order has shipped")
      .greeting("Hello Ana,")
      .line("It arrives within 5 working days.")
      .action("See the order", "/shop/orders/7")   // a path; the button's URL is absolute
      .closing("Thanks, the Shop team")
  ```

  It goes through the framework's Mailable `rwfw.notification`, with the templates
  `rwfw/mail/notification.html.j2` and `.txt.j2`, which the app overrides. It is always `sensitive`, the ledger
  keeps the notification's name, and `/__rwfw/mail` previews it. It is on only when a notification that is on has
  `to_mail`: an app without one still boots without `mail.transports` and `app.url`. An action that is not a path
  of the app ends the job with `fatal: invalid_url`.
- **`MailOut::mailable(m)`**: a Mailable of the app (`rwfw docs mail`), built with `to.address()`. Its envelope
  must go to that address alone, or the job ends with `fatal: recipient_mismatch`: the opt-out and the
  confirmation checked are the ones of the mail that leaves. A `sensitive` notification with a Mailable that is
  not ends with `fatal: not_sensitive`.

**The mail is two jobs.** The notification's hands the mail to the ledger; `mail:<name>` sends it, with the
Mailable's options (queue `mail`, 10 attempts). On Postgres the hand-over happens once, since it commits with the
job's completion. On SQLite a crash between them can send the mail twice.

## A channel of the app

```rust
pub struct Push { client: PushClient }

impl Channel for Push {
    const NAME: &'static str = "push";   // [a-z0-9_]; neither "database" nor "mail"
    type Message = PushMessage;

    async fn send(&self, ctx: &NotifyContext<'_>, to: &Recipient, message: PushMessage)
        -> Result<(), NotifyFailure>
    {
        let user = to.user_id().ok_or_else(|| NotifyFailure::fatal(anyhow!("push needs a user")))?;
        self.client.send(user, message, ctx.idempotency_key()).await?;
        Ok(())
    }
}

impl To<Push> for OrderShipped {
    fn to(&self, _to: &Recipient) -> Option<PushMessage> {
        Some(PushMessage::new(format!("Order {} shipped", self.number)))
    }
}

// via: Via::new().database().to::<Push>()
// main.rs: RwfwApp::new(config).notification_channel(Push::new(..))
```

- The job commits its transaction before `send`: a call to a provider never holds a Postgres transaction open.
- `To<C>::to` returning `None` skips the recipient (`skipped: no_message`).
- An error retries with the notification's backoff; `NotifyFailure::fatal(..)` ends without retrying;
  `NotifyFailure::retry_in(delay, ..)` waits. The error's chain is kept: a refused `state.budgets.acquire(..)?`
  waits without spending an attempt, as in the mail.
- **At least once.** A `send` that worked and a job that then failed to finish sends again.
  `ctx.idempotency_key()` (the delivery, a hash of the recipient and the channel) is the same on every attempt:
  pass it to the provider when it takes one.
- A channel in a `via` that the app did not register refuses the send (`NotifyError::UnknownChannel`).
- **Outside production and the tests**, a channel of the app needs `notifications.deliver: true`, or the boot
  stops: a staging with a copy of production's database does not push to the customers' phones.

`NotifyContext` gives `db()`, `state()`, `get::<T>()`, `delivery()`, `channel()`, `attempt()`,
`is_last_attempt()` and `idempotency_key()`.

## The bell: `<x-bell />`

```html
<!-- web/templates/layouts/app.html.j2, by the user's name -->
<x-bell class="rwfw-bell-up rwfw-bell-start" />
```

The layout of `rwfw new app` has it. It renders nothing when no notification that is on has `to_database`, for a
visitor and for a pending user (`auth.email_confirmation: required`), and in a second `<x-bell>` of the page: one
per page.

- **A frame of its own.** The bell is a `turbo-frame` that loads `/__rwfw/notifications/bell` once per page load
  and stays across Turbo's visits (`data-turbo-permanent`). It shows the badge of the unseen, the newest
  `notifications.bell_items` (10), the unread ones marked, and "Mark all as read".
- **Live.** A notice on the user's channel reloads the frame alone, never the page. While the bell is open the
  reload waits until it closes, so the list does not move under the cursor.
- **Opening it** hides the badge and marks seen what the list shows: a notification that came after the list was
  rendered stays unseen. Nothing is marked read.
- **Clicking a notification** is a form, `POST /__rwfw/notifications/{id}/read` (a link would be marked read by
  Turbo's prefetch on hover). It marks the row read and goes to its `url`, checked again, or back to the page it
  came from. "Mark all as read" moves the user's mark; it updates no row.
- **The safety net.** A Turbo visit reloads a bell older than 60 s, and a tab that becomes visible reloads it.
  It covers the notice that does not arrive: on SQLite with the worker in another process, the notice of a
  notification sent by a job stays in the worker's process.
- **Another user** in the same browser gets a frame with another id (an HMAC of the user, which does not reveal
  the id): Turbo drops the frame of the one before.

**The cost.** With the bell in the layout every signed-in tab opens an SSE connection, also on pages that had no
channel. Each tab counts in `streams.max_per_user` and in one of HTTP/1.1's six connections per origin, and the
proxy needs the SSE settings of `rwfw docs distribution`. A send to many users makes each tab ask for its frame;
the reloads spread over up to 2 s.

**Styling.** The classes are `rwfw-bell-*`, in `/__rwfw/assets/bell.css`: the button takes the page's text
color, and the panel is white unless the variables below say otherwise. `rwfw-bell-up` opens the panel upwards (a bell at the bottom of a sidebar);
`rwfw-bell-start` aligns it to the left. Attributes on `<x-bell>` go to its wrapper. On a screen up to
30rem wide the panel takes the screen's width less a margin (`rwfw-bell-up` puts it at the bottom).

The colors are CSS variables, each with the light color as its fallback, so a page sets them for a dark theme:
`--rwfw-bell-bg` and `--rwfw-bell-fg` (the panel), `--rwfw-bell-border`, `--rwfw-bell-divider` (between items),
`--rwfw-bell-hover`, `--rwfw-bell-unread` (the background of an unread item), `--rwfw-bell-body` and
`--rwfw-bell-muted` (the texts), `--rwfw-bell-link` ("Mark all as read"), `--rwfw-bell-badge-bg`,
`--rwfw-bell-badge-fg` and `--rwfw-bell-shadow`.

```css
@media (prefers-color-scheme: dark) {
  :root { --rwfw-bell-bg: #1f2937; --rwfw-bell-fg: #f9fafb; --rwfw-bell-border: #374151; --rwfw-bell-divider: #374151;
          --rwfw-bell-hover: #374151; --rwfw-bell-unread: #1e3a5f; --rwfw-bell-body: #d1d5db; --rwfw-bell-muted: #9ca3af; }
}
```

**A bell of the app.** `web/templates/rwfw/notifications/bell.html.j2` replaces the frame's content. Its
context:

| Key | What |
|---|---|
| `frame` | the frame's id: keep it on the `<turbo-frame>` |
| `unseen`, `badge` | the count of the unseen (up to 100) and its text (`"99+"`) |
| `items` | the newest rows: `id`, `notification`, `title`, `body`, `url`, `data`, `tenant`, `created_at` (UTC, for a script), `when` (the hour in the bell's zone, below), `read`, `seen` and `read_url` |
| `upto` | the mark of the newest row, for `seen` and "mark all as read" |
| `more` | there are older rows |
| `csrf` | the `_csrf` of the forms |
| `seen_url`, `read_all_url` | the routes of the marks |

The routes answer `Cache-Control: private, no-store`, with the app's template too, and an empty frame (200)
without a session. A component `bell` of the app replaces the whole `<x-bell>`.

**Without Turbo**, or in a page "all notifications", use the API.

## The API

Every call takes the user from the session, `CurrentUser.id`: a `user_id` from the URL or a form lets one user
read or turn off another's.

```rust
state.notify.unseen(&db, user.id).await?;                                 // up to 100
let page = state.notify.list(&db, user.id, Feed::first(20)).await?;      // page.items, page.next
state.notify.list(&db, user.id, Feed::first(20).after(cursor).tenant("acme")).await?;
state.notify.mark_seen(&db, user.id, Some(upto)).await?;                 // None: up to the newest
state.notify.mark_read(&db, user.id, id).await?;                         // Option<Read { url }>
state.notify.mark_all_read(&db, user.id, Some(upto)).await?;
```

- `list` pages by key (`Mark`, the text `"<created_at>_<id>"` in a URL), never by offset. `tenant` keeps the rows
  sent from one tenant; the bell shows all of the user's.
- `mark_read` returns `None` only when the row is not the user's; for a row already read it returns its `url`.
- A client outside the browser listens to the same channel through `streams::Data` (`rwfw docs streams`) and
  reads again through the API.

## Preferences

A user turns a notification off per channel. No row is on; the row of the name wins over the row of `*`, every
notification of the channel; a `mandatory` notification always goes. The switches are read at the send, for every
channel, and again in the worker, for the channels outside the database.

```rust
state.notify.catalog();                                      // the names that are on, with their channels
state.notify.preferences(&db, user.id).await?;               // each switch, with where its value comes from
state.notify.set_preference(&db, user.id, "shop.order_shipped", "mail", false).await?;
state.notify.set_preference(&db, user.id, "*", "mail", false).await?;   // no mail at all
state.notify.clear_preference(&db, user.id, "shop.order_shipped", "mail").await?;
```

- `preferences` gives, for each notification of the catalog and each of its channels (the ones it has a method
  for, then the app's channels), `enabled`, `origin` (`Default`, `Name` or `All`) and `locked` for a `mandatory`
  one. The screen is the app's, with its own labels: the demo's is `/demo/notifications`.
- `set_preference` refuses a name outside the catalog (but `*`), a `mandatory` notification and an unknown
  channel. Through `?` in a handler these are a 400.

### Renaming

```rust
#[notification(name = "shop.order_dispatched", renamed_from = "shop.order_shipped")]
```

The jobs of the old name still in the queue at the deploy run; the switches of the old name still count, and the
new one's win. The boot warns about switches of names no notification has, nor renamed from:
`notifications: 12 preferences name notifications that no longer exist (shop.order_old)`.

## Forgetting

```rust
state.notify.forget_user(&db, user_id).await?;            // the rows, the marks and the switches
state.notify.forget_member(&db, user_id, "acme").await?;  // the rows of that user sent from that tenant
state.notify.forget_about(&db, "auth.user:5f1c..").await?; // the rows of others that speak of that person
```

- **`forget_user`** when the app deletes a user: the tables have no foreign key to `auth_users`, since the core
  does not depend on mod-auth.
- **`forget_member`** when someone leaves a tenant: the bell shows every tenant's rows of the user, and without it
  whoever left would read the tenant's notices for `keep_days`.
- **`forget_about`**: the ready text of "Ana commented on your order" copies Ana's name into other users' rows;
  `about` says whom a row speaks of.

What stays: the jobs still in the queue (a deleted user's ends with `skipped: no_user`, an address's sends), the
mail ledger for `mail.keep_days`, the finished jobs for a day and the dead ones for `jobs.retention.dead_days`
(14), with a `sensitive` notification's arguments cleared, and the logs.

## Configuration

```yaml
notifications:
  keep_days: 90          # 1..3650: the rows past it are deleted, read or not
  bell_items: 10         # 1..50
  max_recipients: 1000   # 1..5000, per send_in
  deliver: false         # the app's channels outside production and the tests
  timezone: America/Sao_Paulo   # the zone of the bell's hours; without it schedule.timezone, and without both UTC
```

The worker's maintenance deletes the rows past `keep_days`, 500 at a time for up to 10 s a round. The marks and the
switches do not expire.

## `/health` and logs

`/health` has `notifications: { table, waiting, oldest_secs }`: whether the tables are there, the jobs of the
notifications that wait in their queues, and how long the oldest one due has waited. Without a notification
there is no key.

- Without the tables the boot logs an `error` (`run the app's migrate command`) and `send_in` refuses with
  `NotifyError::NotMigrated`; a `migrate` after the boot takes effect without a restart.
- A skip logs `notification skipped` (`info`) with the notification, the channel, the reason and the delivery.
- A job that dies logs `notification died` (`warn`), without its data.

## Tests

```rust
#[rwfw_macros::test]
async fn shipping_tells_the_customer(app: TestApp) {
    let ana = UserFactory::new().name("Ana").create(&app).await;
    app.sign_in(ana.id).await;
    app.post("/shop/orders/7/ship").send().await.assert_redirect("/shop/orders/7");

    app.notifications().assert_notified::<OrderShipped>(Recipient::user(ana.id)).await;
    app.notifications().assert_stored(ana.id, |n| n.title == "Order 1042 shipped").await;
    app.jobs().drain().await.assert_all_completed();
    assert_eq!(app.mail().last_to(&ana.email).subject(), "Your order 1042 has shipped");
}
```

`app.notifications()`:

| Call | What |
|---|---|
| `assert_notified::<N>(to).await`, `assert_notified_where::<N>(to, \|n\| ..).await` | `N` reached `to` |
| `assert_not_notified::<N>().await`, `assert_nothing_notified().await` | |
| `stored(user).await`, `assert_stored(user, \|row\| ..).await` | the bell's rows, the newest first |
| `outcomes()` | what each job did: `Queued(MailId)`, `Sent`, `Skipped(Skip)` or `Failed` |
| `assert_skipped::<N>(to, "mail", Skip::OptedOut)` | |
| `render(value, to).await` | `to_database` checked and `to_mail` rendered, without sending: a broken text fails here |
| `handle()` | the app's `Notifications`, for `send`, `preferences` and the API |

- A send counts while one of its rows or jobs is in the database: a send in a transaction that rolled back does
  not, on either database.
- A `Recipient::user` with no row in `auth_users` fails the test at `send_in`: a `vault_id` passed for a
  `user_id` does not go by in silence. Create the user with `UserFactory`.
- The bell is tested with `app.get("/__rwfw/notifications/bell")`, its channel with
  `app.channel_token("rwfw.notifications.{user}", &[("user", &id)], Some(user))`.

## Rules of thumb

- A notice to a user is a notification, never a Mailable sent by hand next to a row of the app's own: the bell,
  the switches and the tests come with it.
- Send in the transaction of the fact, with `send_in`, and on SQLite last.
- `via` from the value and the recipient; what changes before the worker, in `should_send`.
- Ids in the data; the text in the recipient's language, ready.
- The user of the API and of the switches comes from the session.
- `mandatory` only for what the user must get (security, money); everything else can be turned off.
