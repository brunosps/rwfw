---
name: rwfw-cache
description: "Keep a value for a while in an RWFW app: the answer of a provider, a document an identity provider publishes, a slow query's result, a negative lookup. Covers `state.cache` (`get`, `put`, `remember`, `.stale`, `forget`, `forget_prefix`, `for_tenant`, `local()`), invalidation after a change, the drivers, `rwfw cache` and the test helpers. Use before writing a `HashMap` with a time, a `once_cell` of fetched data, or a table of cached values."
---
<!-- rwfw:generated -->

1. Run `rwfw docs cache` and read the whole guide; it is the version of RWFW this app uses.
2. Rules that matter here:
   - a value with a lifetime goes in `state.cache`, never a `static`, a `HashMap` in the state or a
     table of the app's own: `state.cache.remember(key, ttl, || async { .. }).await?` loads once per key
     in each instance and is shared by every instance;
   - every entry has a ttl. Add `.stale(d)` where serving the old value beats an error while the source
     is down (an identity provider's keys, a price list);
   - what depends on the tenant goes through `state.cache.for_tenant(&scope)`; a key of the whole app is
     only for data that is the same for every tenant;
   - invalidate with `forget(key)` **after** the commit of the change (`db.commit().await?`, then
     `forget`), and load through `state.db`, never the request's transaction;
   - the values are JSON: when a field changes its type or its meaning, change the key
     (`"stripe:price:v2:pro"`);
   - the cache is not storage: data that costs money to fetch, or that cannot be computed again, goes in
     a table; sessions never go in the cache;
   - `state.cache.local()` is this instance's memory, for what each instance may hold alone; `forget`
     there reaches only this instance;
   - on SQLite with `cache.driver: database`, never call the cache inside a write transaction;
   - a test looks with `app.cache().assert_cached(key)`, `assert_not_cached`, `get_raw` and `clear`, and
     moves time with `app.travel(..)` after `app.freeze()`.
3. Verify: `cargo test --workspace`. On a running app, `rwfw cache clear --prefix P` empties what a
   change left behind.
