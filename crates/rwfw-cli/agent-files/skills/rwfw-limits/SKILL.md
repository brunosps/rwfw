---
name: rwfw-limits
description: "Limit what comes in or goes out of an RWFW app: a rate limit per address, user or email (`state.limits`, `limits::layer`, `ClientIp`), mod-auth's sign-in limits and their config, or an outbound budget for a provider's API (rate, concurrency, Retry-After pause, circuit breaker, spend cap) with `state.budgets`, and how a job waits for one. Also `rwfw limits` / `rwfw budgets` and the test helpers. Use before counting requests, reading X-Forwarded-For, calling a rate-limited API, or adding a lockout."
---
<!-- rwfw:generated -->

1. Run `rwfw docs limits` and read the whole guide; it is the version of RWFW this app uses.
2. Rules that matter here:
   - declare every rate limit and budget in the module's `src/limits.rs`, which `Module::limits` calls
     (`l.rate("billing.export.user", 5, 1.hours())`, `l.budget("billing.asaas").rate(..).concurrency(..)`),
     or with `RwfwApp::limits(|l| ..)`. Names are dot-separated `[a-z0-9_]` segments starting with the
     module's name; never a counter of your own in a table, a `HashMap` or a `static`;
   - the client's address is the `ClientIp` extractor, never a header read by hand. Behind a proxy with a
     public address, the app needs `server.trusted_proxies`;
   - a limit that counts attempts takes its slot **before** the attempt (`hit`) and gives it back on
     success (`reset` or `Hit::undo`); an infrastructure error, which is not an attempt, gives it back
     too. Never "check first, count after the failure";
   - keys that carry an address or an email are `.sensitive()`;
   - a whole route is `route_layer(limits::layer(name, By::Ip))`; `?` on a `Limited` answers 429 with
     `Retry-After`;
   - a call to a provider takes a permit, `state.budgets.get(name).acquire()` (with `.cost(estimate)` when
     the budget has a spend cap), and ends it with `permit.finish(Outcome::from_parts(status, headers))`
     before any `?` on the answer; `.spent(real)` settles the cost. `.lease(d)` is longer than the HTTP
     client's timeout;
   - in a job, return the `Refused` or the `Limited` with `?`: the job waits without spending an attempt.
     In a request, `.max_wait(d)` waits a little, else the answer is 503;
   - change mod-auth's limits in `limits.rates.auth.*` of the config, never by removing them;
   - tests: a request comes from `192.0.2.10` unless `.from_ip(..)`; `app.limits().assert_limited(name,
     key)`, `assert_not_limited`, `reset_all`; `app.budgets().show(name)`, `pause`, `assert_paused`; a
     test that signs in many times turns `auth.login.*` off with `TestApp::builder().config(..)`.
3. Verify: `cargo test --workspace` (the boot checks every declaration). On a running app,
   `rwfw limits show` and `rwfw budgets show <name>`.
