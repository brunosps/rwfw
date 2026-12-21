---
name: rwfw-streams
description: "Make an RWFW page live: it refreshes by itself when other people or a job change what it shows (an order's progress, a list others add to, a board). Covers channels (`src/channels.rs`, the rule that says who may listen), `<x-stream>` and its `block`, `channel!` and events' `broadcast`, `streams::Data` for a client outside the browser, and the tests with `app.stream`. Use before writing an SSE route, a `setInterval` that reloads a page, or `<turbo-stream-source>`."
---
<!-- rwfw:generated -->

1. Run `rwfw docs streams` and read the whole guide; it is the version of RWFW this app uses.
2. Use it for a page that shows what others, or a job, change, and for a client outside the browser that
   would poll. A page that only the person's own form changes needs none: the redirect after the POST is
   enough.
3. The steps:
   - declare the channel in the module's `src/channels.rs`, handed over by `Module::channels`, with a rule
     that decides who may listen: `c.channel("shop.orders.{id}", |l: Listen| async move { .. })`. An order
     of one person's checks the owner (`l.user()`, `l.param("id")?`); `rules::anyone`,
     `rules::authenticated` and `rules::can("..")` are for what is public, members' or by permission;
   - the page: `<x-stream :channel="channel('shop.orders.{id}', id=order.id)" />`. The page renders as
     always; a message only says "it changed", and the page GETs itself and morphs;
   - the handler or job that changes the data publishes after the write: an event whose `broadcast`
     is the channel, `state.dispatch(&db, OrderShipped { .. })` (the `rwfw-events` skill), or by hand
     `state.bus.publish_in(&db, Message::new(channel!("shop.orders.{id}", id = order.id)?, order.id))`
     in the request's transaction, `publish(..)` after a write through `state.db`;
   - when the live part of the page is one piece (a list beside filters, a menu, a form), wrap it in a
     template block that is one element whose `id` is the block's name, `{% block posts %}<div
     id="posts">..</div>{% endblock %}`, and give the stream `block="posts"`: the refresh then GETs
     and morphs only that block;
   - when someone's access changes (a role taken away, a membership ended), call
     `rwfw_core::streams::recheck_user(&state.bus, &db, user_id)` in the same transaction;
   - a client without a browser (a desktop app, a script) takes a route that answers with
     `streams::Data`, with `.recheck(..)` or `.no_recheck()`, and its own authentication; a device that
     also calls the server over the connection, or must show as online, takes `streams::Socket` (the
     `rwfw-sockets` skill);
   - tests: `app.channel_token(..)`, `app.stream(&[&token]).open().await`, `wait_for("rwfw-open")`, the
     write, `assert_refresh()` and its `channels()`; a block with `app.get(..).blocks(&["posts"])` and
     `.block("posts")` (the `rwfw-testing` skill; `rwfw docs testing`, "Live pages").
4. Pitfalls:
   - a GET never publishes: a page whose GET publishes on its own channel refreshes in a loop;
   - a template variable named `channel` hides the `channel()` function in that scope;
   - the layout needs both morph metas (`turbo-refresh-method` = `morph` and `turbo-refresh-scroll` =
     `preserve`), or each refresh scrolls to the top; a `<turbo-frame src>` on a live page needs
     `refresh="morph"`;
   - the rule is the authorization, not the name: `rules::authenticated` on `shop.orders.{id}` lets any
     signed-in user watch every order;
   - the message carries an id, never HTML or private data;
   - a block inside an `if`, a `for`, or that changes at each render (an hour), or two elements at its
     root, answers with the whole page: the log at `info` says why;
   - the tab whose form made the change refreshes too, after its redirect: that is expected;
   - production needs `RWFW_SECRET_KEY` as soon as a channel is not `nobody`, and a reverse proxy needs
     `proxy_buffering off` on `/__rwfw/stream` (`rwfw docs distribution`).
5. Verify: `cargo test --workspace`; the boot checks every pattern, `channel('..')` and `channel!`, so a
   typo stops `cargo test` or `rwfw dev` with a message that names it.
