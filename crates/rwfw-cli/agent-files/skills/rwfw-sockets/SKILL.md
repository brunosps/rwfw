---
name: rwfw-sockets
description: "Give an RWFW app a hub for devices outside the browser (a desktop that runs tasks, an agent on a machine): one WebSocket per device on a route of the app, with `streams::Socket`, that hears its channels, makes named calls that run as requests (`.on(\"wired.pending\", handler)`, `call.db()`), and keeps the device online in `rwfw_presence` for the pages (`.presence(..)`, `state.streams.online`, `connected`). Covers the route, the calls and their errors, sending a task and fetching what is pending, revocation, presence, and the tests with `app.socket` and `app.streams()`. Use before writing a WebSocket route, a device registry in a static, a heartbeat table, or a poll loop of a desktop client."
---
<!-- rwfw:generated -->

1. Run `rwfw docs sockets` and read the whole guide; it is the version of RWFW this app uses. A page of
   the app stays on `<x-stream>` (the `rwfw-streams` skill); a client that only hears "this changed"
   takes `streams::Data`.
2. Use it when a fleet of clients the app trusts by a token keeps a connection open, calls the server
   over it, and must show as online or offline on a page.
3. The steps:
   - the device's channel in `src/channels.rs`, `c.channel("wired.devices.{id}", rules::nobody)`, and the
     page's channel for presence (`wired.workspaces.{ws}`) with the rule of who may see the board;
   - the route, in `api_routes`, after the app's own extractor that authenticates the device (a Bearer
     token whose hash is in a table; a 401 answers before the upgrade):
     `socket.channels([channel!("wired.devices.{id}", id)?]).key(format!("device:{id}"))
     .presence([..]).with(device).on("wired.pending", pending).on("wired.done", done)
     .recheck(move |state| async move { .. }).response()`; the key is the device's UUID, global to the
     app;
   - each call is `async fn(call: Call<Device>, data: T) -> Result<O, AppError>`; it writes through
     `call.db()` (committed on `Ok`), checks that the data belongs to `call.who()`, and is idempotent by
     the id of its own data (`UPDATE .. WHERE done_at IS NULL`), because a call without a reply may come
     again;
   - to send a task: write the row and `state.bus.publish_in(&db, Message::new(channel!(..)?, task.id))`
     in the same transaction, then `state.streams.connected(&db, &key)` to tell the user whether the
     device was there; the row delivers, the message is a hint;
   - the client calls `pending` on the `open`, on each `resync`, and once after a burst of `message`s,
     sends `{"t":"ping"}` every tick, and reconnects after a `stop` as the guide's table says;
   - to revoke: mark the device and call `rwfw_core::streams::recheck_key(&state.bus, &db, &key)` in the
     same transaction;
   - the page: `<x-stream>` on the presence channel, and `state.streams.online_keys(&db, keys)` in one
     query for the list;
   - tests: `app.socket(path).header("authorization", ..).open().await`, `assert_open`,
     `call::<T>(name, data)`, `assert_message(channel)`, `assert_stop(reason)`; `app.streams().sweep()`
     runs the presence's rounds, with `assert_online`, `assert_connected`, `assert_offline` and
     `app.travel(..)` (`rwfw docs sockets`, "Testing").
4. Pitfalls:
   - no registry of connections in a static, no heartbeat table, no presence written by the connection:
     the instance's presence actor does it, and a second instance would not see a static;
   - `online` counts the grace and `connected` does not; neither is an ack;
   - a channel for presence comes from the database, never from a call's `data`;
   - the `.recheck` runs before calls every 5 s: keep it one indexed query;
   - a socket with a session's cookie must come from the app's own origin (403 otherwise); a native
     client sends a Bearer token and no cookie;
   - never log the `Authorization` header or a token in the query; prefer the header;
   - behind nginx the socket's location needs `proxy_http_version 1.1`, `Upgrade` and `Connection`
     (`rwfw docs distribution`).
5. Verify: `cargo test --workspace`; the route answers 500, with the reason in the log, for a missing
   key, a call name used twice, or `.presence` before `migrate`.
