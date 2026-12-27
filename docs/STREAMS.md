# Live pages

A page that shows what other people change listens to a channel. When a handler writes and then
publishes on that channel, the page GETs itself again and Turbo morphs it in place: the scroll,
the field in focus and what the person typed stay. The page is the same HTML its route renders;
nothing is pushed but "it changed".

```rust
// crates/modules/blog/src/channels.rs: who may listen.
pub fn declare(c: &mut Channels) {
    c.channel("blog.posts", rules::anyone);
}
```

```jinja
{# The list of posts: a live page. #}
<x-stream :channel="channel('blog.posts')" />
```

```rust
// POST /blog/posts, after the post is written: publish on the channel...
let channel = rwfw_core::channel!("blog.posts")?;
state.bus.publish(Message::new(channel, post_id)).await?;

// ...or dispatch an event whose `broadcast` is the channel (docs/EVENTS.md), as the dogfood does.
state.dispatch(&state.db, PostCreated { post_id }).await?;
```

Every `<x-stream>` of a tab shares one connection to `GET /__rwfw/stream`. The connection is
checked when it opens and again while it lives: a logout, a role taken away or an expired session
stops it. The [bus](BUS.md) carries the message to every instance of the app.

## Channels and rules

A module declares its channels in `src/channels.rs`, and its `impl Module` hands them over
(`rwfw new module` generates both):

```rust
use rwfw_core::streams::{Channels, Listen, rules};

pub fn declare(c: &mut Channels) {
    c.channel("shop.board", rules::authenticated);
    c.channel("shop.orders.{id}", |l: Listen| async move {
        // Is the order this user's?
        let Some(user) = l.user() else { return Ok(false) };
        let id: i64 = l.param("id")?;
        OrderRepository::new(l.state().db.clone()).belongs_to(id, user.id).await
    });
}
```

```rust
fn channels(&self, c: &mut rwfw_core::streams::Channels) {
    channels::declare(c)
}
```

An app declares its own with `RwfwApp::new(config).channels(|c| { c.channel(..); })`.

**The pattern** is segments separated by dots. A literal segment is ASCII letters, digits, `_`,
`:` and `-`; a parameter is a whole segment, `{id}`, whose name is lower-case letters, digits and
`_`. By convention the names start with the module's (`shop.`). The prefix `rwfw.` is the
framework's. Two patterns that match the same names (`shop.orders.{id}` and `shop.orders.recent`)
stop the boot.

**A parameter's value** becomes one segment: every byte outside `[A-Za-z0-9_-]` is written `:XX`,
so `acme.com.br` is `acme:2Ecom:2Ebr`, and a value never adds a segment. An empty value, or one
over 100 bytes once encoded, is an error.

**The rule** decides who may listen. It runs when a stream opens and at every check after that
([Revocation and checks](#revocation-and-checks)):

| Rule | Who |
|---|---|
| `rules::anyone` | everyone, with or without a session, a pending user included |
| `rules::authenticated` | an admitted session (not a pending user) |
| `rules::can("shop.orders.view")` | whoever has the permission (the role `admin` has them all) |
| `rules::can_on::<Project>(ProjectAction::View, "id")` | whoever may do that to the resource the parameter `id` names ([AUTH.md](AUTH.md#the-points-that-check)) |
| `rules::nobody` | no page: a channel only [data streams](#outside-the-browser-streamsdata) listen to |
| `async fn(Listen) -> Result<bool, AppError>` | what it says |

A custom rule sees `l.user()` (the admitted user), `l.signed_in()` (the session's user, a pending
one included), `l.can(permission)`, `l.param::<T>(name)`, `l.channel()` and `l.state()`. It
answers `Ok(true)` or `Ok(false)`; a 4xx error (`NotFound`, `Forbidden`, `Unauthorized`,
`BadRequest`, `Validation`) counts as no. Any other error means "cannot say now": at the opening
the page tries again a few seconds later, and at a check the stream stays and checks again in
30 s. `rules::can_on` is the exception: it denies when it cannot say. The rules of one opening have
5 s together. A custom rule's answer is cached for 30 s per session and channel, so the pages of one
tab do not ask the database once each.

**The name is not authorization.** The rule is. A weak rule leaks less than a weak route, since
the refresh GETs the page through its own handler, which checks access as always; but it still
tells a stranger *when* something of someone else's changed. `rules::authenticated` on
`shop.orders.{id}` lets any signed-in user watch the timing of every order. Check the owner.

**At boot** the app stops, with the module and the pattern in the message, when a pattern is
malformed, ambiguous, declared twice or starts with `rwfw.`; when a template calls
`channel('…')` with a pattern that is not declared, with a wrong parameter, or for a `nobody`
channel; and when a `channel!` in the binary names a pattern no module declares:

```
module `shop`: channel pattern "shop.orders-{id}": a parameter is a whole segment: shop.orders-{id}
template shop/orders/show.html.j2:12: channel('shop.order.{id}'): no such channel; did you mean "shop.orders.{id}"?
```

An API token opens no stream and no socket (403), which nothing would close once it is revoked
([API_TOKENS.md](API_TOKENS.md)).

## A live page: `<x-stream>`

```jinja
<x-stream :channel="channel('shop.orders.{id}', id=order.id)" />
```

- **`channel(pattern, **params)`** works like `route()`: the pattern is declared and is not
  `nobody`, every parameter comes and none is left over, and the value goes out as text
  (`order.id` is `"42"`). It gives the channel's *token*: a signed text that says "this page,
  rendered for this session at this instant, asked for this channel". It works only in a page's
  render; a mail, a job or a reactive component's render gets `channel() needs a page request`.
- **The page is private.** A response whose page called `channel()` gets `Cache-Control: private`
  unless the handler set its own: a CDN must not give one person's token to another.
- **A variable named `channel`** (`{% for channel in channels %}`) hides the function in that
  scope.
- **The component** renders a hidden `<rwfw-stream channel="…">` and the framework's script,
  `<script type="module" src="/__rwfw/assets/stream.js?v=…">`. A page without `<x-stream>` loads no
  script. The script is a module from the same origin, so the strict CSP (`script-src 'self'`)
  lets it run, and the stream falls under `default-src 'self'`. An app replaces the component with
  its own `web/templates/components/stream/index.html.j2`, as any template.
- **One connection a tab.** The `<rwfw-stream>` elements of a document join one `EventSource`, with
  the newest token of each name, whatever renders them: the layout, the page, a frame. A morph
  that renders new tokens for the same names keeps the connection.
- **`block="name"`** asks the refresh for that block of the template instead of the whole page
  ([Blocks](#blocks)).
- **Its state.** `connected` is on the elements while the stream listens, and `stalled` when it
  did not open in 10 s (a proxy that buffers). The element is hidden; show the state with a
  sibling or `:has()`:

  ```css
  .live-badge { display: none; }
  main:has(rwfw-stream[connected]) .live-badge { display: inline; }
  ```

**The layout's prerequisites.** The refresh is a morph that keeps the scroll only with these, which
the generated layout has:

```html
<meta name="turbo-refresh-method" content="morph">
<meta name="turbo-refresh-scroll" content="preserve">
```

Without them each message replaces the `<body>` and scrolls to the top. On `localhost` the console
says so, and also names each `<turbo-frame src>` without `refresh="morph"`: a refresh would put
such a frame back to the page's HTML (page 1 of a paginated list, say).

`<x-stream>` needs Turbo, which the script uses as `window.Turbo` without importing it (importing
would turn Turbo Drive on in an app that left it off). Without Turbo the console says so and
nothing happens; such a page uses a [data stream](#outside-the-browser-streamsdata) with its own
script.

## The refresh

On each `rwfw-refresh` the script:

1. **Waits for the visit and the forms in course.** Between `turbo:visit` and `turbo:load`, and
   while a form of the tab is being sent (`turbo:submit-start` to `turbo:submit-end`, 30 s at
   most), a refresh waits, and refreshes that wait join into one. The end of the form lets it go,
   which covers a 422 that stays on the page and a form inside a frame.
2. **GETs the page**, `fetch(location.href)` with `Accept: text/html, application/xhtml+xml` and
   `X-Rwfw-Refresh: 1`, and `X-Rwfw-Flash` with the key of the page's flash when it has one. When
   every channel of the refresh has a `block` here, it asks for the blocks alone
   ([Blocks](#blocks)). See [The flash](#the-flash).
3. **Drops an answer from before a visit.** A counter goes up at each `turbo:visit` and
   `turbo:submit-start`; an answer that arrives after the counter moved is dropped, and the refresh
   is owed again. The answer of an old refresh does not land on the page a form's redirect just
   brought.
4. **Applies it** when the answer is 2xx, a followed redirect or 4xx:
   `Turbo.visit(response.url, { action: "replace", response })`. A redirect to the login
   replaces the page and the history entry; a page on the same path morphs.
5. **Keeps the page** on a 5xx or a network failure: nothing changes on screen, and the refresh
   tries again after 1 s, doubling up to 30 s. A new message joins it.
6. **Keeps what the person types.** During the morph of a stream's refresh, the field in focus and
   every field whose value is not the one its HTML gave (`defaultValue`, `defaultChecked`, the
   selected options) stay as they are. So does a field that shows an error in a form with
   [live validation](FRONTEND.md#live-validation), and the error's message goes with its field: both
   stay, or both change. An `<x-upload>` stays whole (its token, progress and message are the
   browser's: `rwfw docs storage`). The rest of the page updates.
7. **Stops a loop.** More than 5 refreshes in 10 s (blocks included) pause them for 30 s, with a
   console warning:
   some GET publishes on a channel its own page listens to ([GET does not publish](#get-does-not-publish)).

What JavaScript controls (an open menu, a component's tab) goes back to the server's HTML in a
morph. Mark it `data-turbo-permanent` (with an `id`) to keep it.

**On the server**, messages that come together become one refresh: after a refresh, the next one
waits at least `streams.refresh_min_ms` (1000), and the first waits up to 2 ms per subscriber of
the channel (5 s at most), so a channel with 2,000 pages open does not GET at the same millisecond.
The refresh names the channels of the messages it waited for, `{"c":["shop.board"]}`, or is of
everything, `1`: after a gap of the bus, at the opening ([Changed since](#changed-since)), before a
stop, or past 32 channels.

The tab whose form made the change refreshes too: its redirect already brought the new page, and
the refresh that follows finds nothing to change. Sparing it is not done (ROADMAP, "Ainda não
discutido").

### The flash

`X-Rwfw-Refresh` never takes the flash from the `rwfw_flash` cookie, as a prefetch does not: the
flash may be the answer to a form sent from another tab. But the page that did take it would lose
it at its first refresh, and a form that failed validation would lose its errors and `old` input
a moment after they appeared.

So a page that shows a flash does not delete it. It gives the render a random key, renders it as
`<rwfw-stream flash="…">`, and binds the stored row to the key (by its hash) and to the session
(the hash of the `rwfw_session` cookie) for 120 s. The refresh sends the key in `X-Rwfw-Flash`,
and the server shows the same `flash`, `errors` and `old` again, and renders the same key, so the
refreshes that follow work too. A refresh without the key, with another key, from another
session (the person signed in or out in another tab), or after the 120 s, shows nothing.

The row is bound only when the response is a 2xx. A redirect on the way (a login guard, a
trailing slash) leaves the row and the cookie for the page that follows. Frames, `favicon.ico`
and polls that carry the cookie do not find the shown row: nobody looks it up by the cookie.

What it leaves out:

- A form inside a `<turbo-frame>`: the frame's response is not the page, and the page's
  `<rwfw-stream>` has no key for it.
- An app that overrides `components/stream` has to render the `flash` attribute from the shared
  prop `rwfw_flash_key`, as the framework's component does; without it the refresh shows no flash.

## Blocks

A page whose live part is one piece (the list of a page with filters, a menu and a form) asks the
refresh for that piece alone. The piece is a block of the template, one element whose `id` is the
block's name:

```jinja
{% block posts %}
<div id="posts" class="space-y-4">
  {% for post in posts %}{% include "blog/posts/_card.html.j2" %}{% endfor %}
  {% if posts | length == 0 %}<p>No posts yet.</p>{% endif %}
</div>
{% endblock %}

<x-stream :channel="channel('blog.posts')" block="posts" />
```

The script asks for blocks when every channel of the refresh has an `<rwfw-stream>` with a `block`
whose element is on the page, up to 8 names: `X-Rwfw-Block: posts` along with `X-Rwfw-Refresh: 1`.
Otherwise (a channel without `block`, a refresh of everything, a reopening) it asks for the page.
The page chooses: two pages on one channel can each ask for their own block, or for the whole page.

**On the server**, a `View` that renders with 200, without `View::fragment` and without
`Turbo-Frame`, renders the page once and each block. A block comes alone when:

1. it is one element, closed, whose `id` is its name;
2. it is in the rendered page as it is: a block inside a false `if`, inside a `for`, or that changes
   at each render (an hour, a random id) does not;
3. the page has one element with that `id`;
4. the page does not ask for a reload (`turbo-visit-control`).

Then the answer is one `<template data-rwfw-block="name">` per block, with the header
`X-Rwfw-Block: posts`. When one fails, the answer is the whole page, and the log (target
`rwfw::streams`) says why at `info` the first time per template and block, at `debug` after:

```text
a live page's block answers with the whole page (docs/STREAMS.md, "Blocks") template=blog/posts/index block=posts reason="the block is not part of the rendered page, as it renders"
```

A header with an invalid name or more than 8 names is ignored. A handler without `View` ignores it
too, and the script takes what it gets as the whole page. Every `View` answer has
`Vary: Turbo-Frame` and `Vary: X-Rwfw-Block`, and an answer to `X-Rwfw-Refresh` or
`X-Rwfw-Block` has `Cache-Control: private, no-store`.

**In the browser**, each block is checked again (one element with its `id`), loses its `<script>`s
and is applied as a `<turbo-stream action="replace" method="morph">` built through the DOM. The
field in focus and what the person typed inside the block stay, as in a page's refresh; the rest of
the page is not touched, so a `<details>` left open, a scroll inside a list or a controller's state
outside the block stay as they were. A block that does not pass makes the script refresh the whole
page, with a warning on `localhost`:

```text
[rwfw-stream] the blocks of a refresh are not one element each with the block's name as id; the page refreshes whole (docs/STREAMS.md, "Blocks")
```

**The cost:** the handler runs whole and the server renders the page and then the blocks, so it
spends more CPU, not less. The gain is in the browser: less HTML, a smaller morph, and the rest of
the page left alone.

The frames of R03 (`Turbo-Frame`) are not used for this: the links inside a frame navigate inside
it.

## Frames

A part of the page that loads from a route of its own, a `<turbo-frame src>`, can listen by itself:
a message on its channel reloads the frame, and the page stays. This is how the notification bell
works (docs/NOTIFICATIONS.md):

```jinja
<turbo-frame id="inbox-{{ user_id }}" src="{{ route('/inbox') }}" refresh="morph"
             data-turbo-permanent></turbo-frame>
<x-stream :channel="channel('app.inbox.{user}', user=user_id)" :frame="'inbox-' ~ user_id" />
```

The value of `frame` is an expression (`:frame`) whenever it has a variable: a plain
`frame="inbox-{{ user_id }}"` reaches the element as written, braces and all.

The script reloads the frame (`frame.reload()`) when every `<rwfw-stream>` of the channel on the
page has a `frame`, and that `<turbo-frame src>` is on the page. Otherwise the page refreshes, as
without `frame`, with a warning on `localhost` when the frame is missing.

- **A batch with channels of both kinds** reloads the frames, and the page follows the other
  channels: whole, or by blocks. With no other channel, the page is not asked for.
- **A refresh of everything** (a gap, an opening, a token of another key) refreshes the page and
  also reloads the permanent frames, which neither the morph nor a visit touch. A frame that is
  not permanent comes back with the page.
- **The reload waits a random 0 to 2 s**, so that one message to many people does not come back as
  many GETs at the same instant. It comes at most once a frame every 2 s, and the messages
  meanwhile join it. It stays out of the 5-in-10-s breaker of the page's refresh. During a visit
  it waits for `turbo:load`.
- **The page can hold it.** Before each reload the frame receives `rwfw:before-frame-reload`
  (bubbles, cancellable). A cancelled reload is tried again a second later, until it goes. The bell
  holds its reload while its menu is open, so that the list does not move under the pointer.
- **`refresh="morph"`** keeps what is open inside the frame; without it the reload replaces the
  frame's content.

**Where the `<x-stream>` goes.** Put it next to the frame, rendered with the page. Inside a
permanent frame it would keep the token of the frame's first load, older than the page. The script
leaves the tokens of a channel that only reloads frames out of the age of the page, so such a token
does not make the next visit reopen the stream from an old instant.

## Publishing: `channel!`

Write, then publish. The message says "it changed"; the page reads the database again, so the
write must be there before the message:

```rust
// In the request's transaction: the message goes out at the commit, not at all on a rollback.
state.bus
    .publish_in(&db, Message::new(channel!("shop.orders.{id}", id = order.id)?, order.id))
    .await?;

// Written through `state.db` (it commits at once): publish now.
state.bus.publish(Message::new(channel!("blog.posts")?, post_id)).await?;
```

`rwfw_core::channel!(pattern, params…)` checks at compile time that the parameters match the
pattern (`unknown parameter "order"; the pattern has {id}`), and the boot checks that the pattern
is declared. It encodes each value as a channel does and gives
`Result<ChannelName, ChannelError>`, which converts into `AppError`, `BusError` and a job's error;
only an empty or too long value fails. `Message::new("shop.orders.42", id)` with a plain string
still works, but nothing checks it: `1.2` would go to `shop.orders.1.2`, which no page hears.

An [event](EVENTS.md)'s `broadcast` publishes the same way, with `publish_in` on the connection
of the dispatch, after its listeners.

A job that reports progress does the same (the dogfood's `demo.export`,
`crates/modules/demo/src/export.rs`): each step writes its percent through `ctx.state().db` and
then publishes on `demo.exports.{id}`; the end dispatches `ExportFinished`, whose `broadcast` goes
out with the job's completion, so the page reads "done".

Every `channel!` linked into a binary is checked at the boot of every app built in that binary.
A crate whose tests use `channel!` keeps them in a `[[test]]` of their own when other test
binaries build apps without that channel ([Testing](#testing)).

## The protocol

`stream.js` speaks it, and a [data stream](#outside-the-browser-streamsdata) reuses it. Version 1.

```
GET /__rwfw/stream?c=<token>&c=<token>&since=<ms>&r=<back|retry>
```

- `c`: the tokens, in name order. Past 6 KB of URL the script leaves the last ones out and says so
  in the console; the server reads the first `streams.max_channels` (50).
- `since`: "the page knows everything up to this instant", in ms of the system clock: the oldest
  `t` of the tokens on the first opening, then the last `id` the stream sent while in sync.
- `r`: why it opens again: `back` (the tab came back, the bfcache, a page restored from Turbo's
  cache) or `retry` (an error, the lifetime, a stop that waits). Absent on the first opening.

**The token** is `1.<t>.<u>.<c>.<mac>`: the version; the instant the page's request arrived, in
base 36; the first 8 bytes of an HMAC of the session's user id, in base64url (`-` without a
session); the channel's name; and a 16-byte HMAC of the rest. It has no expiry: an `EventSource`
reconnects with the same URL, and the `u` and the rule at each connection do that job.

**The events**:

| Event | Data | When |
|---|---|---|
| `rwfw-open` | `{"v":1,"hide":30}` | first, after a 2 KB comment that goes through proxies' buffers; `retry:` 1 to 10 s |
| `rwfw-refresh` | `{"c":[…]}` or `1` | GET the page again: the channels that changed, or everything |
| `rwfw-tick` | `0` | every `streams.tick_secs` (15) of silence |
| `rwfw-stop` | `{"reason":…}` | the last event ([Stops](#stops)) |

An event carries an `id` (an instant) only when the stream is in sync: the bus is listening and
no refresh is owed. The script moves its `since` to that id, and keeps the old one while a refresh
is owed, so a reopening never skips one. `hide` is how long a hidden tab keeps the stream
(`streams.hidden_close_secs`).

The script reconnects itself: on an error it closes the `EventSource` (the browser would reconnect
with a `Last-Event-ID` the script does not control) and opens again with `r=retry` after 1 s,
doubling up to 30 s, ±30%. The wait goes back to 1 s after 60 s connected. On `https:` (HTTP/2) a
new set of channels opens before the old connection closes; on `http:` (development, the desktop,
HTTP/1.1) the old one closes first.

### The endpoint

`GET /__rwfw/stream` checks, from the cheapest to the dearest:

1. **The origin.** A navigation (`Sec-Fetch-Mode: navigate`) gets 403. `Sec-Fetch-Site` must be
   `same-origin`; without it, `Origin` must be the request's `Host` (or the `X-Forwarded-Host` of a
   trusted proxy) or `app.url`.
2. **The form**: the query and each token, its MAC and its channel's pattern.
3. **The session**: the user of the session's cookie, a pending one included, must be the `u` of
   every token.
4. **The rate** of openings ([Slots](#slots-rate-and-proxies)).
5. **A slot.**
6. **The rules**, one after the other, with 5 s together.
7. **The subscription**, one for all the channels.
8. **The refresh the opening owes** ([Changed since](#changed-since)).

### Stops

Any status but 200 ends an `EventSource` for good, so every refusal but the navigation is a 200
with events: an optional `rwfw-refresh`, then `rwfw-stop`. The reason tells the script when to try
again:

| Reason | When | The script |
|---|---|---|
| `invalid` | a token out of shape, an unknown pattern, a refused origin | stays closed until the tokens change; `console.error` |
| `invalid` with `"key":true` | a token signed with another key (the secret changed, a restart without one) | refreshes the page, once a tab in 10 minutes, and opens with the new tokens |
| `signed_out` | the `u` is not the session's (logout, expiry, another account, a blocked one) | opens again when the page comes back with new tokens: signed in as another person, or as the same one by a session that has a new value |
| `denied` | the rule says no | opens again when the person navigates to other tokens, not on the stream's own refresh |
| `full` | a slot or the rate (`retry`: 60 to 300 s) | tries again after `retry`, or when the tab comes back |
| `renew` | the lifetime, the shutdown, a rule that could not decide at the opening (`retry`) | opens again with `r=retry` after `retry` |

A stop found at a check (`signed_out`, `denied`) and the stop of a reopening (`r` present) come
after a `rwfw-refresh`: the page GETs what the person may see now, often the login.

## Changed since

The page is rendered at `t`, and its stream subscribes a moment later. A message in between would
be lost without the bus's memory: the last instant each channel had a message, for
`bus.history_secs` (600) and up to `bus.history_max` channels (100,000, the oldest forgotten
first). The instance also knows since when it knows: since it started listening, since the end of
its last gap, the window, and the oldest instant it had to forget.

At the opening, with `since` (2 s of slack for clocks and rounding):

- a message on one of the channels at or after `since − 2 s`: **refresh at once**;
- `since` before what the instance knows (plus 2 s): **unknown**. With `r=back`, or a `since`
  older than the window, refresh at once; at the instance's edge (just after a boot or a gap),
  refresh after a random wait of up to `bus.refresh_jitter_ms` or 5 ms per opening of the last
  minute, whichever is longer, so the pages of a deploy do not GET at once;
- otherwise nothing.

A gap of the bus (the database went away; messages may have been lost) owes every stream a refresh
with the same random wait. On Postgres the listener starts at the first subscription, so the first
page after a boot may refresh once.

`/health` says what the instance knows: `streams.open`, `streams.refreshes_per_second` and
`streams.known_since`.

## Revocation and checks

A stream is checked again while it lives: its session (the `u` of its tokens) and then its rules.
A check that says no sends the refresh and then `signed_out` or `denied`.

- **Periodically**, every `streams.recheck_secs` (300), ±10%, the first one at a random moment.
- **On a notice**, within 2 s (and no sooner than 2 s after the last check):
  - the logout publishes `auth.signed_out` with the user's id (`rwfw_core::streams::SIGNED_OUT`),
    and revoking sessions publishes `auth.sessions_revoked`: that user's streams check;
  - code that changes someone's access (a role, a permission, a deactivation) tells the streams:

    ```rust
    rwfw_core::streams::recheck_user(&state.bus, &state.db, user_id).await?;
    rwfw_core::streams::recheck_all(&state.bus, &state.db).await?; // a role of many people
    ```

    `recheck_all` spreads the checks over up to 30 s. The notices travel on the bus, in the
    connection `db` given (a transaction sends them at its commit), and reach every instance.
- **At the end of its lifetime**, `streams.max_lifetime_secs` (3600), ±10%: the owed refresh, then
  `renew`, and the page opens again through the whole endpoint.

A check that cannot decide (the database is down, a rule's error) keeps the stream and tries again
in 30 s; `rules::can_on` denies instead, and the page opens again when the person navigates. A
pending user listens where the rule lets them: `rules::anyone` and a rule that reads `l.signed_in()`
do, `rules::authenticated` does not. Whoever owes the second step ([SECOND_FACTOR.md](SECOND_FACTOR.md)) is
nobody here, and only `rules::anyone` lets them in.

## Outside the browser: `streams::Data`

A route of the app can serve the same protocol behind its own authentication, for a desktop, a
phone or a page without Turbo:

```rust
use rwfw_core::{channel, streams};

/// GET /sync/events: the desktop hears "this user's index changed".
async fn events(data: streams::Data, device: DeviceAuth) -> Result<Response, AppError> {
    let name = channel!("sync.users.{user}", user = device.user_id)?;
    let device_id = device.id;
    Ok(data
        .channels([name])
        .user(device.user_id)                 // its slots, and the notices of that user
        .key(format!("device:{device_id}"))   // recheck_key(&bus, &db, "device:7")
        .recheck(move |state| async move {    // every recheck_secs and on the notices
            DeviceRepository::new(state.db.clone()).is_active(device_id).await
        })
        .response())
}
```

- `streams::Data` is an extractor. It reads `Last-Event-ID` and `?since=` (the later one), the
  client's address, and checks the origin as the endpoint does; a client without a browser sends no
  `Origin` and passes.
- The channels are `ChannelName`s from `channel!`, of declared patterns; `rules::nobody` will do,
  since the route's authentication decides. `ChannelName::unchecked(text)` exists, but a name read
  from the client would let it listen to anything; a name no pattern matches is refused.
- **The check is not optional.** `.response()` exists only after `.recheck(f)` or `.no_recheck()`.
  `f` answers as a rule does: `Ok(false)` or a 4xx stops the stream with `denied`, another error
  keeps it and asks again in 30 s. The block of the account given with `.user(..)` is checked by the
  framework, with `.no_recheck()` too ([AUTH.md](AUTH.md#blocking-an-account)).
- **The events**: `rwfw-open` (`{"v":1}`), `rwfw-tick` and `rwfw-stop` as above; each message, at
  once and without joining, as an unnamed event, `{"channel":"sync.users.42","id":"9001"}`, with the
  instant it arrived as its `id`; and `rwfw-resync` instead of the refresh: "fetch again by your
  cursor", on an opening that is behind ([Changed since](#changed-since)) and after a gap.
- **Presence**: `.presence(channels)` keeps the `.key` online in `rwfw_presence` while the stream
  lives, and tells `channels` when it comes and goes; without a key it is a 500. The reads,
  `state.streams.online(&db, key)` and `connected`, are in [Sockets](SOCKETS.md#presence).

A client that also calls the server, over the same connection, uses a WebSocket:
[Sockets](SOCKETS.md).

**The client**:

- An `EventSource` serves a page with the session's cookie. A client with a header of its own uses a
  reader of SSE over `fetch`, or its language's.
- The `since` always comes from the server, never from the client's clock (a desktop whose clock
  runs ahead would miss changes): the `id` of the last event, or `streams::now_ms()` returned by
  the app's fetch route along with its data.
- So as not to miss what changes between the first fetch and the subscription, open the stream,
  wait for `rwfw-open`, then fetch; or pass the instant the fetch returned as `since`.
- After a `rwfw-resync` or a reconnection, wait a random moment of your own before fetching, so a
  deploy does not become a wave of heavy fetches.

## Slots, rate and proxies

- **Slots** per instance, taken before the rules: `streams.max_per_user` (30) per user, and
  `streams.max_per_ip` (200) per address without a session, counted by the IPv6 prefix of the
  limits (`limits.ipv6_prefix`). A client whose address is unknown (a trusted proxy that sent no
  `X-Forwarded-For`) shares 30 × `max_per_ip`, with a warning once. A full bucket gives its oldest
  stream `full` and takes the new one: a dead connection (a closed laptop) does not hold the slot
  of whoever comes back.
- **The instance's ceiling**, `streams.max_total`, counts the pages, the data streams and the
  [sockets](SOCKETS.md): `auto` is 80% of the open files the process may have. rwfw raises the soft
  `RLIMIT_NOFILE` to the hard one (Unix) and reads it at boot when the app declares a channel, with
  any rule, and else at the first stream (a socket of calls only); set `LimitNOFILE` in the systemd
  unit ([Distribution](DISTRIBUTION.md)). Full, the new stream gets `full`.
- **The rate** of openings, 60 a minute per user or address with bursts of 20; above it, `full`
  (a 429 would end the `EventSource`).
- **A hidden tab** closes its stream after `streams.hidden_close_secs` (30; 5 in a declared
  development) and opens with `r=back` when it comes back. HTTP/1.1 allows six connections per
  server per browser; with hidden tabs closed, only the visible windows count. In development a
  window holds two (the livereload and the stream), and the livereload also closes when hidden.

### Proxies

The stream sends `Cache-Control: no-cache, no-transform` and `X-Accel-Buffering: no`, opens with a
2 KB comment, and ticks every 15 s. Behind nginx: `proxy_buffering off` on `/__rwfw/stream`,
`proxy_read_timeout` above the tick, `proxy_set_header Host $host` (the origin check compares
it), `large_client_header_buffers` large enough for the URL (nginx answers 414 above its buffer,
`4 8k` by default), and `http2 on;` so the six-connection limit does not apply
([Distribution](DISTRIBUTION.md)). Traefik and Cloudflare pass with the tick. When the
`rwfw-open` does not arrive in 10 s, the script marks the elements `stalled`, says so in the
console and tries again.

## The key

The tokens are signed with a key of their own: an HMAC of the base key with `"rwfw.streams:"` and
the `env`, so a secret copied from staging to production does not make one's tokens valid in the
other, and a token is never a reactive one.

| Situation | Base key |
|---|---|
| `secret_key` / `RWFW_SECRET_KEY` set | the secret |
| no secret, `env` declared `development` or `test` | derived from the project's directory |
| no secret, `env` not declared | random per process, with a warning: each restart makes open pages reload once, and more than one instance needs the secret |
| the desktop (`rwfw-tauri`) | random per run, given by the shell; `secret_key` stays unset |
| no secret, `production` or another declared `env`, a channel that is not `nobody`, a role that serves HTTP | the boot stops: ``streams: RWFW_SECRET_KEY is required when env is production and module `shop` declares channels`` |

Changing the key makes each open tab refresh once and take new tokens (`invalid` with `key`).

## Configuration

```yaml
streams:
  tick_secs: 15            # 5 to 50
  recheck_secs: 300        # 30 to 3600
  max_lifetime_secs: 3600  # 300 to 86400, ±10%
  hidden_close_secs: 30    # 0 to 3600; 5 in a declared development when unset
  refresh_min_ms: 1000     # 0 to 10000
  max_per_user: 30         # 1 to 1000, per instance
  max_per_ip: 200          # 1 to 100000, without a session, per instance
  max_total: auto          # auto (80% of the open files) or 1 to 1000000
  max_channels: 50         # 1 to 200
  # The sockets and the presence: docs/SOCKETS.md, "Configuration".
  socket_max_message_bytes: 16384
  socket_max_reply_bytes: 262144
  socket_queue: 16
  socket_calls_per_minute: 120
  socket_calls_in_flight: 32
  socket_call_secs: 30
  socket_call_recheck_secs: 5
  socket_drain_secs: 5
  socket_write_secs: 10
  socket_max_per_key: 2
  presence_ttl_secs: 60
  presence_grace_secs: 15
bus:
  history_secs: 600        # 60 to 86400
  history_max: 100000      # 1000 to 1000000
```

A value out of range or an unknown key stops the boot (`streams.recheck_secs must be from 30 to
3600`). With SQLite, declared channels and a `role` other than `all`, the boot warns: the bus lives
in one process, so what a worker in another process publishes never reaches the pages.

## Testing

The test app reads a stream over a real connection: `app.stream(..)` opens it on one `serve()` of
the app, with the session's cookie of the jar (the in-memory requests read the whole body, so they
cannot read a stream).

```rust
#[rwfw_macros::test]
async fn a_new_post_refreshes_the_list(app: TestApp) {
    let token = app.channel_token("blog.posts", &[], None);
    let mut stream = app.stream(&[&token]).open().await;
    stream.wait_for("rwfw-open").await;

    app.sign_in_admin().await;
    app.post("/blog/posts").form(&[("title", "Live"), ("body", BODY)]).await.assert_status(303);
    stream.assert_refresh().await;
}
```

- `app.channel_token(pattern, &[("id", "42")], Some(user.id))` makes the token a page of that
  user's session would have; or read it from a page's `<rwfw-stream channel="…">`.
- `app.stream(&[&token])` takes `.since(ms)`, `.back()`, `.retry()`, `.header(name, value)` and
  `.same_origin()`, then `.open().await`.
- `app.data_stream("/sync/events")` opens a route of the app's own ([`streams::Data`](#outside-the-browser-streamsdata)).
- A `TestStream` has `next_event()`, `wait_for(name)`, `assert_refresh()`,
  `assert_stopped("denied")`, `assert_quiet(duration)` (ticks allowed) and `next_message()` (a data
  stream's message). `StreamEvent::channels()` reads a refresh's channels; `None` is "everything".
- Blocks: `app.get(path).blocks(&["posts"])` sends the two headers, `response.block("posts")` gives
  the block's HTML (and fails when the whole page came), and `assert_full_page()` checks that the
  whole page came.
- `rwfw_core::streams::recheck_user(&app.state().bus, app.db(), user)` sends the notice a role
  change would; `app.sign_out()` publishes `auth.signed_out` as the logout does; `app.travel(..)`
  moves the clock the checks read.
- The harness sets `streams.refresh_min_ms: 0` and accepts `streams.*` values below their range,
  for a lifetime or a check in seconds.
- A page rendered in the instance's first 2 s refreshes once at its opening ([Changed
  since](#changed-since)); a test that checks for silence waits that long, or opens without
  `since`.

## GET does not publish

A GET that publishes on a channel its own page listens to makes a loop: the page refreshes, its GET
publishes, the page refreshes. The script stops it after 5 refreshes in 10 s and says so in the
console. Publish where the data changes: in the POST, the job, the command. The same goes for an
[event](EVENTS.md) with `broadcast`.
