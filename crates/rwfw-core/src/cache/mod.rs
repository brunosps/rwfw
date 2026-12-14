//! The cache (R21): values with a time to live, shared by every instance. The guide is
//! `docs/CACHE.md`.
//!
//! ```ignore
//! use rwfw_core::schedule::Units;
//!
//! let price: Price = state
//!     .cache
//!     .remember("stripe:price:pro", 1.hours(), || async { stripe.price("pro").await })
//!     .await?;
//!
//! let jwks: Jwks = state
//!     .cache
//!     .local()
//!     .remember("idp:jwks", 5.minutes(), || fetch_jwks(&http))
//!     .stale(1.hours())
//!     .await?;
//! ```
//!
//! The values go as JSON. A value that no longer reads as the type asked is a miss. An error of
//! the database is a miss too: the app never gets an error from the cache, only from its own
//! load. The `database` driver keeps the entries in `rwfw_cache`; `memory` and `local()` in this
//! process.

pub(crate) mod admin;
mod database;
mod flight;
mod memory;

use std::fmt;
use std::future::{Future, IntoFuture};
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sea_orm::DatabaseConnection;
use serde::Serialize;
use serde::de::DeserializeOwned;

use self::database::Over;
use self::flight::{Backoffs, Flights, Join};
use self::memory::{Entry, MemoryCache};
use crate::clock::Clock;
use crate::config::{CacheConfig, StoreDriver};
use crate::scope::Scope;
use crate::services::{Cursor, Store, Swept, duration_micros, micros};

/// The deadline of one operation of the cache on the database.
const DEADLINE: Duration = Duration::from_secs(1);
/// The load of a `remember` gets this long unless `.load_timeout` says otherwise.
const LOAD_TIMEOUT: Duration = Duration::from_secs(30);
/// A key longer than this is stored as its digest.
const MAX_KEY: usize = 200;
/// One write in this many, on average, sweeps a batch of the table.
const SWEEP_EVERY: f64 = 50.0;

/// The error a task that waited for another's load gets when that load failed. The task that
/// loaded gets its own error.
#[derive(Debug, Clone, thiserror::Error)]
#[error("the cache's load of this key failed in another task: {0}")]
pub struct LoadFailed(String);

/// `state.cache`: see the [module](self).
#[derive(Clone)]
pub struct Cache {
    inner: Arc<Inner>,
    local: Arc<Inner>,
    tenant: Arc<str>,
}

impl fmt::Debug for Cache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cache")
            .field("driver", &self.inner.driver())
            .field("tenant", &self.tenant)
            .finish_non_exhaustive()
    }
}

struct Inner {
    kind: Kind,
    flights: Flights,
    backoffs: Backoffs,
    clock: Clock,
    max_ttl: Duration,
    max_value: usize,
    cursor: Cursor,
    sweeping: AtomicBool,
}

enum Kind {
    Memory(MemoryCache),
    /// The table, and the memory where a `remember` keeps a value while the database fails.
    Database {
        store: Store,
        fallback: MemoryCache,
    },
}

/// What a read found: `start` is the clock of the read, where a load begins.
struct Lookup {
    start: i64,
    value: Option<Vec<u8>>,
    fresh: bool,
}

impl Inner {
    fn driver(&self) -> &'static str {
        match self.kind {
            Kind::Memory(_) => "memory",
            Kind::Database { .. } => "database",
        }
    }

    fn now(&self) -> i64 {
        micros(self.clock.now())
    }

    fn failing(&self) -> bool {
        match &self.kind {
            Kind::Database { store, .. } => store.failing(),
            Kind::Memory(_) => false,
        }
    }

    fn from_memory(memory: &MemoryCache, tenant: &str, key: &str, now: i64) -> Lookup {
        match memory.get(tenant, key, now) {
            Some(entry) => Lookup {
                start: now,
                fresh: entry.fresh_until > now,
                value: entry.value.clone(),
            },
            None => Lookup {
                start: now,
                value: None,
                fresh: false,
            },
        }
    }

    /// Read a key. `remember` reads the instance's memory when the database fails (`fallback`).
    async fn read(&self, tenant: &str, key: &str, fallback: bool) -> Lookup {
        match &self.kind {
            Kind::Memory(memory) => Self::from_memory(memory, tenant, key, self.now()),
            Kind::Database {
                store,
                fallback: memory,
            } => match store.run(DEADLINE, database::get(store, tenant, key)).await {
                Ok(read) => Lookup {
                    start: read.now,
                    value: read.value,
                    fresh: read.fresh,
                },
                Err(_) if fallback => Self::from_memory(memory, tenant, key, self.now()),
                Err(_) => Lookup {
                    start: self.now(),
                    value: None,
                    fresh: false,
                },
            },
        }
    }

    /// Write a key; `true` when it went to the database, for the sweep.
    async fn write(
        &self,
        tenant: &str,
        key: &str,
        value: Option<Vec<u8>>,
        fresh: Duration,
        live: Duration,
        over: Over,
    ) -> bool {
        let fresh_us = duration_micros(fresh);
        let live_us = duration_micros(live).max(fresh_us);
        let entry = |now: i64, value: Option<Vec<u8>>| Entry {
            value,
            written_at: now,
            fresh_until: now.saturating_add(fresh_us),
            expires_at: now.saturating_add(live_us),
        };
        match &self.kind {
            Kind::Memory(memory) => {
                let now = self.now();
                if let Over::WrittenBy(start) = over
                    && memory
                        .get(tenant, key, now)
                        .is_some_and(|current| current.written_at > start)
                {
                    return false;
                }
                memory.put(tenant, key, entry(now, value));
                false
            }
            Kind::Database {
                store,
                fallback: memory,
            } => {
                let written = store
                    .run(
                        DEADLINE,
                        database::put(store, tenant, key, value.clone(), fresh_us, live_us, over),
                    )
                    .await;
                match written {
                    Ok(()) => true,
                    Err(_) => {
                        // A `remember` keeps the value in the instance while the database fails,
                        // so a database that is down does not make every request a load.
                        if matches!(over, Over::WrittenBy(_)) {
                            memory.put(tenant, key, entry(self.now(), value));
                        }
                        false
                    }
                }
            }
        }
    }
}

fn check_key(key: &str) {
    if key.is_empty() {
        panic!("cache: the key is empty");
    }
}

/// A key as stored: as it is up to 200 bytes; longer, or starting with `#`, as `#` and its
/// SHA-256 in base64url, which never collides with a key stored as it is.
fn stored_key(key: &str) -> String {
    use base64::Engine as _;
    use sha2::Digest as _;
    if key.len() > MAX_KEY || key.starts_with('#') {
        let digest = sha2::Sha256::digest(key.as_bytes());
        return format!(
            "#{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
        );
    }
    key.to_string()
}

fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Option<T> {
    match serde_json::from_slice(bytes) {
        Ok(value) => Some(value),
        Err(_) => {
            tracing::debug!(
                target: "rwfw::cache",
                "cache: the stored value does not decode as {}; treating it as a miss",
                std::any::type_name::<T>()
            );
            None
        }
    }
}

impl Cache {
    /// The cache of `build_app`: `db` is the services' pool.
    pub(crate) fn new(config: &CacheConfig, db: &DatabaseConnection, clock: Clock) -> Self {
        let largest = config.max_value_kb.saturating_mul(1024) + MAX_KEY as u64 + 200;
        let memory = |mb: u64| MemoryCache::new(mb.saturating_mul(1 << 20), largest);
        let driver = crate::limits::resolve_driver(
            config.driver,
            sea_orm::ConnectionTrait::get_database_backend(db),
        );
        let kind = match driver {
            StoreDriver::Database => Kind::Database {
                store: Store::new(
                    db.clone(),
                    clock.clone(),
                    "cache",
                    "reads are misses and writes are dropped",
                ),
                fallback: memory(config.memory_mb),
            },
            _ => Kind::Memory(memory(config.memory_mb)),
        };
        let inner = |kind| {
            Arc::new(Inner {
                kind,
                flights: Flights::default(),
                backoffs: Backoffs::default(),
                clock: clock.clone(),
                max_ttl: Duration::from_secs(config.max_ttl_secs),
                max_value: usize::try_from(config.max_value_kb.saturating_mul(1024))
                    .unwrap_or(usize::MAX),
                cursor: Cursor::default(),
                sweeping: AtomicBool::new(false),
            })
        };
        Self {
            inner: inner(kind),
            local: inner(Kind::Memory(memory(config.local_mb))),
            tenant: Arc::from(""),
        }
    }

    /// The cache in this instance's memory, with the same API: for what every instance may hold
    /// apart, such as an identity provider's keys.
    pub fn local(&self) -> Cache {
        Cache {
            inner: self.local.clone(),
            local: self.local.clone(),
            tenant: self.tenant.clone(),
        }
    }

    /// A cache whose keys are the tenant's of `scope`: two tenants never read each other's keys.
    /// A scope without a tenant is a programming error: it panics, so that the value does not
    /// fall into the app's space.
    pub fn for_tenant(&self, scope: &Scope) -> Cache {
        let Some(tenant) = scope.tenant_id() else {
            panic!("cache: for_tenant needs a scope with a tenant");
        };
        Cache {
            inner: self.inner.clone(),
            local: self.local.clone(),
            tenant: Arc::from(tenant),
        }
    }

    /// `database` or `memory`.
    pub fn driver(&self) -> &'static str {
        self.inner.driver()
    }

    /// `/health`'s `cache`.
    pub(crate) fn health(&self) -> serde_json::Value {
        serde_json::json!({ "driver": self.driver(), "failing": self.inner.failing() })
    }

    /// The value of `key`, if it is there, fresh, and reads as `T`. An error of the database is
    /// `None`.
    pub async fn get<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        check_key(key);
        let stored = stored_key(key);
        let lookup = self.inner.read(&self.tenant, &stored, false).await;
        if !lookup.fresh {
            return None;
        }
        decode(&lookup.value?)
    }

    /// The JSON of `key` as stored, fresh or stale, for the test helpers.
    #[cfg(feature = "testing")]
    pub(crate) async fn get_raw(&self, key: &str) -> Option<serde_json::Value> {
        check_key(key);
        let stored = stored_key(key);
        let lookup = self.inner.read(&self.tenant, &stored, false).await;
        if !lookup.fresh {
            return None;
        }
        serde_json::from_slice(&lookup.value?).ok()
    }

    /// Store `value` for `ttl`, cut to `cache.max_ttl_secs`. A value larger than
    /// `cache.max_value_kb`, or one that does not serialize, is not stored. Store after the
    /// commit of what the value comes from.
    pub async fn put<T: Serialize + ?Sized>(&self, key: &str, value: &T, ttl: Duration) {
        check_key(key);
        let Some(bytes) = self.encode(value) else {
            return;
        };
        let ttl = self.cut(ttl);
        let stored = stored_key(key);
        self.inner.flights.discard(&self.tenant, &stored);
        self.inner.backoffs.clear(&self.tenant, &stored);
        let written = self
            .inner
            .write(&self.tenant, &stored, Some(bytes), ttl, ttl, Over::Always)
            .await;
        self.after_write(written);
    }

    /// The value of `key`, or the one `load` gives, stored for `ttl` and returned. One load per
    /// key in this instance: the tasks that ask during it get its value, or its error as
    /// [`LoadFailed`]. `.stale(d)` keeps serving the old value for `d` while one task reloads,
    /// and when the reload fails; `.load_timeout(d)` (30 s by default) bounds the load.
    pub fn remember<'a, T, F, Fut, E>(
        &'a self,
        key: &'a str,
        ttl: Duration,
        load: F,
    ) -> Remember<'a, T, F>
    where
        T: Serialize + DeserializeOwned + Send + 'a,
        F: FnOnce() -> Fut + Send + 'a,
        Fut: Future<Output = Result<T, E>> + Send + 'a,
        E: Into<anyhow::Error> + Send + 'a,
    {
        Remember {
            cache: self,
            key,
            ttl,
            stale: None,
            load_timeout: LOAD_TIMEOUT,
            load,
            value: PhantomData,
        }
    }

    /// Invalidate `key`: a short tombstone in its place, so that a load that began before it
    /// does not write the old value back; a load running in this instance returns its value
    /// without storing it. Call it after the commit of what changed.
    pub async fn forget(&self, key: &str) {
        check_key(key);
        let stored = stored_key(key);
        let inner = &self.inner;
        inner.flights.discard(&self.tenant, &stored);
        inner.backoffs.clear(&self.tenant, &stored);
        match &inner.kind {
            Kind::Memory(memory) => memory.remove(&self.tenant, &stored),
            Kind::Database { fallback, .. } => {
                fallback.remove(&self.tenant, &stored);
                let tombstone = LOAD_TIMEOUT * 2;
                let written = inner
                    .write(
                        &self.tenant,
                        &stored,
                        None,
                        tombstone,
                        tombstone,
                        Over::Always,
                    )
                    .await;
                if !written {
                    tracing::warn!(
                        target: "rwfw::cache",
                        "cache: a forget did not reach the database; the old value stays until \
                         its ttl"
                    );
                }
                self.after_write(written);
            }
        }
    }

    /// Delete the keys that start with `prefix`. It finds only keys stored as they are (up to
    /// 200 bytes, not starting with `#`), and leaves no tombstone: a load running elsewhere may
    /// write the old value back.
    pub async fn forget_prefix(&self, prefix: &str) {
        let inner = &self.inner;
        inner.flights.discard_prefix(&self.tenant, prefix);
        match &inner.kind {
            Kind::Memory(memory) => memory.remove_prefix(&self.tenant, prefix),
            Kind::Database { store, fallback } => {
                fallback.remove_prefix(&self.tenant, prefix);
                let _ = store
                    .run(
                        DEADLINE,
                        database::forget_prefix(store, &self.tenant, prefix),
                    )
                    .await;
            }
        }
    }

    /// Forget everything this instance holds in memory: the `memory` driver, `local()`, and what
    /// `remember` kept while the database failed.
    #[cfg(feature = "testing")]
    pub(crate) fn clear_memory(&self) {
        for inner in [&self.inner, &self.local] {
            match &inner.kind {
                Kind::Memory(memory) => memory.clear(),
                Kind::Database { fallback, .. } => fallback.clear(),
            }
        }
    }

    /// Sweep a batch of `rwfw_cache` (the database driver): `(deleted, done)`.
    pub(crate) async fn sweep(&self) -> anyhow::Result<(u64, bool)> {
        let Kind::Database { store, .. } = &self.inner.kind else {
            return Ok((0, true));
        };
        let now = store.now_sql();
        let swept = store
            .background(
                Duration::from_secs(2),
                crate::services::sweep(store.db(), now, Swept::Cache, &self.inner.cursor),
            )
            .await?;
        Ok(swept)
    }

    fn after_write(&self, written: bool) {
        if !written || self.inner.clock.is_controlled() {
            return;
        }
        if crate::jobs::random_unit() * SWEEP_EVERY >= 1.0 {
            return;
        }
        if self.inner.sweeping.swap(true, Ordering::SeqCst) {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            self.inner.sweeping.store(false, Ordering::SeqCst);
            return;
        };
        let cache = self.clone();
        runtime.spawn(async move {
            let _ = cache.sweep().await;
            cache.inner.sweeping.store(false, Ordering::SeqCst);
        });
    }

    fn encode<T: Serialize + ?Sized>(&self, value: &T) -> Option<Vec<u8>> {
        match serde_json::to_vec(value) {
            Ok(bytes) if bytes.len() <= self.inner.max_value => Some(bytes),
            Ok(bytes) => {
                tracing::debug!(
                    target: "rwfw::cache",
                    size = bytes.len(),
                    "cache: the value is larger than cache.max_value_kb; not stored"
                );
                None
            }
            Err(error) => {
                tracing::debug!(
                    target: "rwfw::cache",
                    "cache: the value does not serialize ({error}); not stored"
                );
                None
            }
        }
    }

    fn cut(&self, ttl: Duration) -> Duration {
        if ttl > self.inner.max_ttl {
            tracing::debug!(
                target: "rwfw::cache",
                "cache: a ttl of {} s cut to cache.max_ttl_secs",
                ttl.as_secs()
            );
            return self.inner.max_ttl;
        }
        ttl
    }

    /// The ttl a `remember` stores: up to 10% less, at random, so instances that loaded
    /// together do not expire together. None under a test's clock.
    fn spread(&self, ttl: Duration) -> Duration {
        if self.inner.clock.is_controlled() {
            return ttl;
        }
        ttl.mul_f64(1.0 - 0.1 * crate::jobs::random_unit())
    }

    async fn remember_with<T, F, Fut, E>(
        &self,
        key: &str,
        ttl: Duration,
        stale: Option<Duration>,
        load_timeout: Duration,
        load: F,
    ) -> anyhow::Result<T>
    where
        T: Serialize + DeserializeOwned + Send,
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = Result<T, E>> + Send,
        E: Into<anyhow::Error> + Send,
    {
        check_key(key);
        let stored = stored_key(key);
        let tenant = self.tenant.clone();
        let inner = &self.inner;
        let ttl = self.cut(ttl);
        let mut load = Some(load);
        loop {
            let lookup = inner.read(&tenant, &stored, true).await;
            let mut old: Option<T> = None;
            if let Some(bytes) = &lookup.value
                && let Some(value) = decode::<T>(bytes)
            {
                if lookup.fresh {
                    return Ok(value);
                }
                if stale.is_some() {
                    old = Some(value);
                }
            }
            // A stale value goes back at once while another task reloads, or while the last
            // reload's failure holds the key.
            if let Some(value) = old.take() {
                if inner.flights.in_flight(&tenant, &stored)
                    || inner.backoffs.active(&tenant, &stored, inner.now())
                {
                    return Ok(value);
                }
                old = Some(value);
            }
            let leader = match inner.flights.join(&tenant, &stored) {
                Join::Follower(receiver) => {
                    if let Some(value) = old {
                        return Ok(value);
                    }
                    match flight::wait(receiver).await {
                        Some(Ok(bytes)) => {
                            return serde_json::from_slice(&bytes).map_err(anyhow::Error::from);
                        }
                        Some(Err(message)) => return Err(LoadFailed(message.to_string()).into()),
                        // The leader went away: try again, perhaps as the leader.
                        None => continue,
                    }
                }
                Join::Leader(leader) => leader,
            };
            let load = load
                .take()
                .expect("a task leads one load and returns from it");
            let loaded = match tokio::time::timeout(load_timeout, load()).await {
                Ok(Ok(value)) => Ok(value),
                Ok(Err(error)) => Err(error.into()),
                Err(_) => Err(anyhow::anyhow!(
                    "cache: the load took longer than {} s (load_timeout)",
                    load_timeout.as_secs_f64()
                )),
            };
            return match loaded {
                Ok(value) => {
                    let bytes = match serde_json::to_vec(&value) {
                        Ok(bytes) => bytes,
                        Err(error) => {
                            leader.finish(Err(Arc::new(error.to_string())));
                            return Err(error.into());
                        }
                    };
                    let discarded = leader.finish(Ok(Arc::new(bytes.clone())));
                    inner.backoffs.clear(&tenant, &stored);
                    if !discarded && bytes.len() <= inner.max_value {
                        let fresh = self.spread(ttl);
                        let live = fresh + stale.unwrap_or_default();
                        let written = inner
                            .write(
                                &tenant,
                                &stored,
                                Some(bytes),
                                fresh,
                                live,
                                Over::WrittenBy(lookup.start),
                            )
                            .await;
                        self.after_write(written);
                    } else if !discarded {
                        tracing::debug!(
                            target: "rwfw::cache",
                            size = bytes.len(),
                            "cache: the value is larger than cache.max_value_kb; not stored"
                        );
                    }
                    Ok(value)
                }
                Err(error) => {
                    leader.finish(Err(Arc::new(format!("{error:#}"))));
                    match old {
                        Some(value) => {
                            let pause = duration_micros((ttl / 10).min(Duration::from_secs(30)));
                            let now = inner.now();
                            inner
                                .backoffs
                                .set(&tenant, &stored, now.saturating_add(pause), now);
                            tracing::warn!(
                                target: "rwfw::cache",
                                "cache: the reload of a stale value failed ({error:#}); serving \
                                 the stale value"
                            );
                            Ok(value)
                        }
                        None => Err(error),
                    }
                }
            };
        }
    }
}

/// A `remember`, to await: `.stale(d)` and `.load_timeout(d)` before the `.await`.
#[must_use = "a remember does nothing until it is awaited"]
pub struct Remember<'a, T, F> {
    cache: &'a Cache,
    key: &'a str,
    ttl: Duration,
    stale: Option<Duration>,
    load_timeout: Duration,
    load: F,
    value: PhantomData<fn() -> T>,
}

impl<T, F> Remember<'_, T, F> {
    /// Keep the value `d` past its ttl: the first task after the ttl reloads and waits, the
    /// others get the old value at once; a failed reload keeps the old value, with a warning,
    /// and no reload for `min(ttl/10, 30 s)`.
    pub fn stale(mut self, d: Duration) -> Self {
        self.stale = Some(d);
        self
    }

    /// How long the load may take (30 s by default): longer is an error for every task that
    /// waits for it.
    pub fn load_timeout(mut self, d: Duration) -> Self {
        self.load_timeout = d;
        self
    }
}

impl<'a, T, F, Fut, E> IntoFuture for Remember<'a, T, F>
where
    T: Serialize + DeserializeOwned + Send + 'a,
    F: FnOnce() -> Fut + Send + 'a,
    Fut: Future<Output = Result<T, E>> + Send + 'a,
    E: Into<anyhow::Error> + Send + 'a,
{
    type Output = anyhow::Result<T>;
    type IntoFuture = Pin<Box<dyn Future<Output = anyhow::Result<T>> + Send + 'a>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.cache.remember_with(
            self.key,
            self.ttl,
            self.stale,
            self.load_timeout,
            self.load,
        ))
    }
}

/// Delete the database driver's entries: all, a tenant's, or those under a prefix, for the
/// commands and the test helpers.
#[cfg(feature = "testing")]
pub(crate) async fn clear_table(
    db: &impl sea_orm::ConnectionTrait,
    tenant: Option<&str>,
    prefix: Option<&str>,
) -> Result<u64, sea_orm::DbErr> {
    database::clear(db, tenant, prefix).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_keys_and_hash_keys_are_digests() {
        assert_eq!(stored_key("user:1"), "user:1");
        assert!(stored_key(&"k".repeat(201)).starts_with('#'));
        assert_ne!(stored_key("#x"), "#x");
        assert_eq!(stored_key("#x").len(), 44);
    }
}
