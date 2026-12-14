//! Rate limits (R21): "N per period, burst B" by key, shared by every instance. The guide is
//! `docs/LIMITS.md`.
//!
//! ```ignore
//! use rwfw_core::limits::Limits;
//! use rwfw_core::schedule::Units;
//!
//! // In a module's `limits`, or in `RwfwApp::limits`:
//! pub fn declare(l: &mut Limits) {
//!     l.rate("billing.export.user", 5, 1.hours()).burst(2);
//! }
//!
//! // In a handler: 429 with `Retry-After` when the user exports too often.
//! state.limits.rate("billing.export.user").hit(&user.id.to_string()).await?;
//! ```
//!
//! Each key keeps one instant, the GCRA's `tat` ([`gcra`]). The `database` driver keeps it in
//! `rwfw_rate_limits`, the `memory` driver in this process; `auto` is `database` on Postgres and
//! `memory` on SQLite.

pub(crate) mod admin;
pub mod config;
mod database;
pub(crate) mod gcra;
pub mod layer;
mod memory;

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection};
use sha2::{Digest, Sha256};

pub use self::config::{BudgetOverride, LimitsConfig, RateOverride};
use self::gcra::{Decision, Params};
pub use self::layer::{By, layer};
use self::memory::{MemoryHit, MemoryStore, Refusals};
use crate::client_ip::ClientIp;
use crate::clock::Clock;
use crate::config::StoreDriver;
use crate::services::{Cursor, Store, Swept, duration_micros, micros};

/// The deadline of one operation of the rate limits on the database.
const DEADLINE: Duration = Duration::from_secs(1);
/// One write in this many, on average, sweeps a batch of `rwfw_rate_limits`.
const SWEEP_EVERY: f64 = 50.0;
/// The unknown clients share one key with this many times the limit.
const UNKNOWN_FACTOR: i64 = 30;
/// The key of the unknown clients.
const UNKNOWN_KEY: &str = "?";
/// A key longer than this is stored as its digest.
const MAX_KEY: usize = 200;
/// The most a limit may allow per second.
const MAX_PER_SECOND: f64 = 1_000_000.0;
const MAX_LIMIT: u32 = 1_000_000;
const MAX_PERIOD: Duration = Duration::from_secs(30 * 24 * 3600);

/// What a limit does while its database fails (or times out).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Fail {
    /// Count in this process's memory until the database answers: each instance counts from
    /// zero, up to N times the limit. The default.
    #[default]
    Open,
    /// Refuse, with a 503 and `Retry-After: 1`: for a limit whose purpose is security.
    Closed,
}

/// The limits and budgets of an app: what `Module::limits` and `RwfwApp::limits` fill.
#[derive(Default)]
pub struct Limits {
    pub(crate) rates: Vec<RateLimit>,
    pub(crate) budgets: Vec<crate::budget::BudgetDeclaration>,
    /// The module declaring now, for the message of a name declared twice; `rwfw` may use the
    /// prefix `rwfw.`.
    pub(crate) module: String,
}

impl Limits {
    pub(crate) fn new() -> Self {
        Self {
            module: "app".to_string(),
            ..Self::default()
        }
    }

    /// A rate limit: `limit` hits per `period` for each key, with a burst of `limit` unless
    /// `.burst(..)` says less.
    pub fn rate(&mut self, name: &str, limit: u32, period: Duration) -> &mut RateLimit {
        self.rates.push(RateLimit {
            name: name.to_string(),
            module: self.module.clone(),
            limit,
            period,
            burst: None,
            on_error: Fail::Open,
            sensitive: false,
        });
        self.rates.last_mut().expect("just pushed")
    }

    /// An outbound budget: the calls to a provider, shared by every instance. See
    /// [`crate::budget`].
    pub fn budget(&mut self, name: &str) -> &mut crate::budget::BudgetDeclaration {
        self.budgets
            .push(crate::budget::BudgetDeclaration::new(name, &self.module));
        self.budgets.last_mut().expect("just pushed")
    }
}

/// One rate limit, as declared.
#[derive(Debug, Clone)]
pub struct RateLimit {
    name: String,
    module: String,
    limit: u32,
    period: Duration,
    burst: Option<u32>,
    on_error: Fail,
    sensitive: bool,
}

impl RateLimit {
    /// How many hits may come at once, from 1 to the limit (the default). After the burst, one
    /// every `period / limit`.
    pub fn burst(&mut self, burst: u32) -> &mut Self {
        self.burst = Some(burst);
        self
    }

    /// What the limit does while the database fails: [`Fail::Open`] by default.
    pub fn on_error(&mut self, fail: Fail) -> &mut Self {
        self.on_error = fail;
        self
    }

    /// The keys are personal data (an e-mail): they are stored as an HMAC with the app's secret,
    /// never as they are.
    pub fn sensitive(&mut self) -> &mut Self {
        self.sensitive = true;
        self
    }
}

/// A name of a limit or budget: 1 to 100 bytes of dot-separated `[a-z0-9_]+` segments.
pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name.split('.').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        })
}

/// The checks of a name, with `kind` ("rate limit", "budget") in the message.
pub(crate) fn check_name(kind: &str, name: &str, framework: bool) -> anyhow::Result<()> {
    if !valid_name(name) {
        anyhow::bail!(
            "{kind} `{name}`: the name must be 1 to 100 bytes of dot-separated [a-z0-9_] segments"
        );
    }
    if let Some(segment) = name.split('.').find(|segment| config::is_field(segment)) {
        anyhow::bail!("{kind} `{name}`: the segment `{segment}` is a config field name; rename it");
    }
    if name.starts_with("rwfw.") && !framework {
        anyhow::bail!("{kind} `{name}`: the prefix `rwfw.` is reserved for rwfw");
    }
    Ok(())
}

/// A rate limit checked at the boot, with the config's numbers.
#[derive(Debug)]
pub(crate) struct Declared {
    pub(crate) name: String,
    pub(crate) limit: u32,
    pub(crate) period: Duration,
    pub(crate) burst: u32,
    pub(crate) enabled: bool,
    pub(crate) fail: Fail,
    pub(crate) sensitive: bool,
    params: Params,
}

fn check_numbers(name: &str, limit: u32, period: Duration, burst: u32) -> anyhow::Result<()> {
    let per_second = f64::from(limit) / period.as_secs_f64();
    if !(1..=MAX_LIMIT).contains(&limit)
        || period < Duration::from_secs(1)
        || period > MAX_PERIOD
        || !(1..=limit).contains(&burst)
        || per_second > MAX_PER_SECOND
    {
        anyhow::bail!(
            "rate limit `{name}`: the limit must be 1 to 1000000, the period 1 s to 30 days, the \
             burst 1 to the limit, and at most 1000000 per second"
        );
    }
    Ok(())
}

/// Check the declared rate limits and apply `limits.rates`. Names are checked together with the
/// budgets' by the caller (`check_all`).
pub(crate) fn check(
    rates: Vec<RateLimit>,
    config: &LimitsConfig,
    framework: bool,
) -> anyhow::Result<Vec<Declared>> {
    let mut list = Vec::with_capacity(rates.len());
    for rate in rates {
        check_name("rate limit", &rate.name, framework || rate.module == "rwfw")?;
        let burst = rate.burst.unwrap_or(rate.limit);
        check_numbers(&rate.name, rate.limit, rate.period, burst)?;
        let mut declared = Declared {
            params: Params::new(rate.limit, duration_micros(rate.period), burst),
            name: rate.name,
            limit: rate.limit,
            period: rate.period,
            burst,
            enabled: true,
            fail: rate.on_error,
            sensitive: rate.sensitive,
        };
        if let Some(over) = config.rates.get(&declared.name) {
            let limit = over.limit.unwrap_or(declared.limit);
            let period = over
                .period_secs
                .map_or(declared.period, Duration::from_secs);
            // A new limit without a new burst keeps the burst at most the limit.
            let burst = over
                .burst
                .unwrap_or(if over.limit.is_some() && rate.burst.is_none() {
                    limit
                } else {
                    declared.burst.min(limit)
                });
            check_numbers(&declared.name, limit, period, burst)
                .map_err(|error| anyhow::anyhow!("limits.rates.{}: {error}", declared.name))?;
            declared.limit = limit;
            declared.period = period;
            declared.burst = burst;
            declared.enabled = over.enabled.unwrap_or(true);
            declared.params = Params::new(limit, duration_micros(period), burst);
        }
        list.push(declared);
    }
    Ok(list)
}

/// The names of all limits and budgets, once each, with the module of each in the message of a
/// name declared twice; and every name in `limits.rates` and `limits.budgets` declared.
pub(crate) fn check_all(limits: &Limits, config: &LimitsConfig) -> anyhow::Result<()> {
    let mut seen: HashMap<&str, &str> = HashMap::new();
    let declared = limits
        .rates
        .iter()
        .map(|rate| (rate.name.as_str(), rate.module.as_str()))
        .chain(
            limits
                .budgets
                .iter()
                .map(|budget| (budget.name(), budget.module())),
        );
    for (name, module) in declared {
        if let Some(first) = seen.insert(name, module) {
            anyhow::bail!(
                "rate limit `{name}` is declared twice (modules `{first}` and `{module}`)"
            );
        }
    }
    let rate_names: Vec<&str> = limits.rates.iter().map(|rate| rate.name.as_str()).collect();
    if let Some(name) = config
        .rates
        .keys()
        .find(|name| !rate_names.contains(&name.as_str()))
    {
        anyhow::bail!(
            "limits.rates.{name}: no rate limit with this name is declared (declared: {})",
            list(&rate_names)
        );
    }
    let budget_names: Vec<&str> = limits.budgets.iter().map(|budget| budget.name()).collect();
    if let Some(name) = config
        .budgets
        .keys()
        .find(|name| !budget_names.contains(&name.as_str()))
    {
        anyhow::bail!(
            "limits.budgets.{name}: no budget with this name is declared (declared: {})",
            list(&budget_names)
        );
    }
    Ok(())
}

fn list(names: &[&str]) -> String {
    if names.is_empty() {
        "none".to_string()
    } else {
        names.join(", ")
    }
}

/// `state.limits`: the rate limits of the app.
#[derive(Clone)]
pub struct Limiter {
    inner: Arc<Inner>,
}

struct Inner {
    rates: HashMap<String, Arc<Declared>>,
    /// `Some` for the `database` driver.
    store: Option<Store>,
    driver: StoreDriver,
    /// The `memory` driver, or where a `Fail::Open` limit counts while the database fails.
    memory: MemoryStore,
    refusals: Refusals,
    clock: Clock,
    /// `HMAC(secret_key, "rwfw.limits")`, for the sensitive keys.
    subkey: Option<[u8; 32]>,
    warned_unknown: AtomicBool,
    warned_never: AtomicBool,
    /// Where the sweep of `rwfw_rate_limits` stopped, and whether one is running.
    cursor: Cursor,
    sweeping: AtomicBool,
}

impl fmt::Debug for Limiter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Limiter")
            .field("driver", &self.inner.driver)
            .field("rates", &self.inner.rates.len())
            .finish_non_exhaustive()
    }
}

/// The driver `auto` resolves to on this backend.
pub(crate) fn resolve_driver(driver: StoreDriver, backend: DatabaseBackend) -> StoreDriver {
    match (driver, backend) {
        (StoreDriver::Auto, DatabaseBackend::Sqlite) => StoreDriver::Memory,
        (StoreDriver::Auto, _) => StoreDriver::Database,
        (driver, _) => driver,
    }
}

/// The subkey of the sensitive keys: `HMAC(secret_key, "rwfw.limits")`, so the key that signs
/// the reactive tokens is not used again.
pub(crate) fn subkey(secret: &[u8]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(secret).expect("HMAC takes any key");
    mac.update(b"rwfw.limits");
    mac.finalize().into_bytes().into()
}

/// How a key is stored: a sensitive one as the HMAC (or, without a secret, the SHA-256) of the
/// name and the key; a long one, or one that starts with `#`, as `#` and its SHA-256. Every
/// digest is base64url.
pub(crate) fn stored_key(
    name: &str,
    key: &str,
    sensitive: bool,
    subkey: Option<&[u8; 32]>,
) -> String {
    if sensitive {
        let digest: Vec<u8> = match subkey {
            Some(subkey) => {
                let mut mac =
                    <Hmac<Sha256> as Mac>::new_from_slice(subkey).expect("HMAC takes any key");
                mac.update(name.as_bytes());
                mac.update(&[0]);
                mac.update(key.as_bytes());
                mac.finalize().into_bytes().to_vec()
            }
            None => {
                let mut hash = Sha256::new();
                hash.update(name.as_bytes());
                hash.update([0]);
                hash.update(key.as_bytes());
                hash.finalize().to_vec()
            }
        };
        return URL_SAFE_NO_PAD.encode(digest);
    }
    if key.len() > MAX_KEY || key.starts_with('#') {
        return format!(
            "#{}",
            URL_SAFE_NO_PAD.encode(Sha256::digest(key.as_bytes()))
        );
    }
    key.to_string()
}

impl Limiter {
    /// The limiter of `build_app`: `db` is the services' pool.
    pub(crate) fn new(
        declared: Vec<Declared>,
        config: &LimitsConfig,
        db: &DatabaseConnection,
        clock: Clock,
        secret: Option<&[u8]>,
    ) -> Self {
        let driver = resolve_driver(config.driver, db.get_database_backend());
        let store = (driver == StoreDriver::Database).then(|| {
            Store::new(
                db.clone(),
                clock.clone(),
                "rate limits",
                "follow their on_error (Open counts in memory, Closed refuses)",
            )
        });
        Self {
            inner: Arc::new(Inner {
                rates: declared
                    .into_iter()
                    .map(|declared| (declared.name.clone(), Arc::new(declared)))
                    .collect(),
                store,
                driver,
                memory: MemoryStore::new(config.memory_keys),
                refusals: Refusals::default(),
                clock,
                subkey: secret.map(subkey),
                warned_unknown: AtomicBool::new(false),
                warned_never: AtomicBool::new(false),
                cursor: Cursor::default(),
                sweeping: AtomicBool::new(false),
            }),
        }
    }

    /// The rate limit `name`. A name nobody declared is a programming error: it panics.
    pub fn rate(&self, name: &str) -> Rate {
        self.try_rate(name).unwrap_or_else(|| {
            panic!(
                "rate limit `{name}` is not declared: declare it in a module's `limits` or in \
                 `RwfwApp::limits`"
            )
        })
    }

    /// The rate limit `name`, if it is declared.
    pub fn try_rate(&self, name: &str) -> Option<Rate> {
        self.inner.rates.get(name).map(|declared| Rate {
            limiter: self.clone(),
            declared: declared.clone(),
        })
    }

    /// The names of the declared rate limits, in order.
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.inner.rates.keys().cloned().collect();
        names.sort();
        names
    }

    /// `database` or `memory`.
    pub fn driver(&self) -> &'static str {
        self.inner.driver.as_str()
    }

    /// Whether the database failed less than 5 s ago.
    pub fn failing(&self) -> bool {
        self.inner.store.as_ref().is_some_and(Store::failing)
    }

    /// `/health`'s `limits`.
    pub(crate) fn health(&self) -> serde_json::Value {
        serde_json::json!({ "driver": self.driver(), "failing": self.failing() })
    }

    /// Forget every key in this process: the memory driver and the remembered refusals.
    #[cfg(feature = "testing")]
    pub(crate) fn clear_memory(&self) {
        self.inner.memory.clear();
        self.inner.refusals.clear();
    }

    /// Sweep a batch of `rwfw_rate_limits` (the database driver): `(deleted, done)`.
    pub(crate) async fn sweep(&self) -> anyhow::Result<(u64, bool)> {
        let Some(store) = &self.inner.store else {
            return Ok((0, true));
        };
        let now = store.now_sql();
        let swept = store
            .background(
                Duration::from_secs(2),
                crate::services::sweep(store.db(), now, Swept::RateLimits, &self.inner.cursor),
            )
            .await?;
        Ok(swept)
    }

    /// After a write of the database driver: one in ~50 sweeps a batch in the background (not
    /// under a controlled clock, which a test moves by hand).
    fn after_write(&self) {
        if self.inner.clock.is_controlled() || crate::jobs::random_unit() * SWEEP_EVERY >= 1.0 {
            return;
        }
        if self.inner.sweeping.swap(true, Ordering::SeqCst) {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            self.inner.sweeping.store(false, Ordering::SeqCst);
            return;
        };
        let limiter = self.clone();
        runtime.spawn(async move {
            let _ = limiter.sweep().await;
            limiter.inner.sweeping.store(false, Ordering::SeqCst);
        });
    }

    fn now(&self) -> i64 {
        micros(self.inner.clock.now())
    }

    pub(crate) fn stored_key(&self, declared: &Declared, key: &str) -> String {
        stored_key(
            &declared.name,
            key,
            declared.sensitive,
            self.inner.subkey.as_ref(),
        )
    }
}

/// A declared rate limit, from [`Limiter::rate`].
#[derive(Clone)]
pub struct Rate {
    limiter: Limiter,
    declared: Arc<Declared>,
}

impl fmt::Debug for Rate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Rate")
            .field("name", &self.declared.name)
            .finish_non_exhaustive()
    }
}

/// Where a hit was counted, for its undo.
#[derive(Debug, Clone, Copy)]
enum Place {
    Memory,
    Database,
}

impl Rate {
    pub fn name(&self) -> &str {
        &self.declared.name
    }

    /// Take one slot of `key`: `Err(Limited)` when the key has none.
    pub async fn hit(&self, key: &str) -> Result<Hit, Limited> {
        self.hit_n(key, 1).await
    }

    /// Take `n` slots (a weight). More than the burst never passes, and is refused without going
    /// to the database.
    pub async fn hit_n(&self, key: &str, n: u32) -> Result<Hit, Limited> {
        let params = self.declared.params;
        self.take(key, n, params).await
    }

    /// `hit` by the client's address. An unknown client counts in one key shared by all the
    /// unknown ones, with 30 times the limit and the burst.
    pub async fn hit_ip(&self, ip: &ClientIp) -> Result<Hit, Limited> {
        match ip.key() {
            Some(key) => self.hit(key).await,
            None => {
                self.warn_unknown(ip);
                let params = self.declared.params.times(UNKNOWN_FACTOR);
                self.take(UNKNOWN_KEY, 1, params).await
            }
        }
    }

    /// `hit` by `key` and the client's address together, `{key}|{address}`: the attempts on one
    /// account from one client. An unknown client counts in `{key}|?`, with 30 times the limit
    /// and the burst, as in [`Rate::hit_ip`].
    pub async fn hit_with_ip(&self, key: &str, ip: &ClientIp) -> Result<Hit, Limited> {
        let joined = with_ip(key, ip);
        match ip.key() {
            Some(_) => self.hit(&joined).await,
            None => {
                self.warn_unknown(ip);
                let params = self.declared.params.times(UNKNOWN_FACTOR);
                self.take(&joined, 1, params).await
            }
        }
    }

    /// `reset` of the key [`Rate::hit_with_ip`] counts in.
    pub async fn reset_with_ip(&self, key: &str, ip: &ClientIp) {
        self.reset(&with_ip(key, ip)).await;
    }

    fn warn_unknown(&self, ip: &ClientIp) {
        let inner = &self.limiter.inner;
        if !inner.warned_unknown.swap(true, Ordering::Relaxed) {
            let cause = ip.unknown.map_or("unknown", |why| why.describe());
            tracing::warn!(
                target: "rwfw::limits",
                { limit.name = %self.declared.name },
                "rate limit `{}`: the client address is unknown ({cause}); such requests share \
                 one key",
                self.declared.name
            );
        }
    }

    /// Whether a hit now would be refused, without taking anything.
    pub async fn check(&self, key: &str) -> Result<(), Limited> {
        let declared = &self.declared;
        if !declared.enabled {
            return Ok(());
        }
        check_key(declared, key);
        let inner = &self.limiter.inner;
        let stored = self.limiter.stored_key(declared, key);
        let now = self.limiter.now();
        let decision = match &inner.store {
            None => inner
                .memory
                .check(&declared.name, &stored, now, 1, declared.params),
            Some(store) => {
                if let Some(wait) = inner.refusals.get(&declared.name, &stored, now) {
                    return Err(self.limited(Some(wait)));
                }
                match store
                    .run(DEADLINE, database::read(store, &declared.name, &stored))
                    .await
                {
                    Ok((tat, now)) => gcra::hit(tat, now, 1, declared.params),
                    Err(_) => match declared.fail {
                        Fail::Open => {
                            inner
                                .memory
                                .check(&declared.name, &stored, now, 1, declared.params)
                        }
                        Fail::Closed => return Err(self.unavailable()),
                    },
                }
            }
        };
        match decision {
            Decision::Allowed { .. } => Ok(()),
            Decision::Refused { retry_after } => Err(self.limited(Some(retry_after))),
        }
    }

    /// Forget `key`, the refusal this instance remembers included; the other instances let it
    /// go within 5 s. A database that fails is logged, as any failure of the limits.
    pub async fn reset(&self, key: &str) {
        let declared = &self.declared;
        check_key(declared, key);
        let inner = &self.limiter.inner;
        let stored = self.limiter.stored_key(declared, key);
        inner.memory.reset(&declared.name, &stored);
        inner.refusals.forget(&declared.name, &stored);
        if let Some(store) = &inner.store {
            let _ = store
                .run(
                    DEADLINE,
                    database::reset(store, &declared.name, Some(&stored)),
                )
                .await;
        }
    }

    async fn take(&self, key: &str, n: u32, params: Params) -> Result<Hit, Limited> {
        let declared = &self.declared;
        if !declared.enabled || n == 0 {
            return Ok(Hit::none());
        }
        check_key(declared, key);
        let inner = &self.limiter.inner;
        if i64::from(n) > params.burst {
            if !inner.warned_never.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    target: "rwfw::limits",
                    { limit.name = %declared.name },
                    "rate limit `{}`: a hit of weight {n} is above the burst {} and never passes",
                    declared.name,
                    params.burst
                );
            }
            return Err(self.limited(None));
        }
        let stored = self.limiter.stored_key(declared, key);
        let Some(store) = &inner.store else {
            return self.take_in_memory(stored, n, params);
        };
        let now = self.limiter.now();
        if let Some(wait) = inner.refusals.get(&declared.name, &stored, now) {
            return Err(self.limited(Some(wait)));
        }
        let taken = store
            .run(
                DEADLINE,
                database::hit(store, &declared.name, &stored, n, params),
            )
            .await;
        if let Ok(Some(_)) = &taken {
            self.limiter.after_write();
        }
        match taken {
            Ok(Some(taken)) if taken.allowed => Ok(Hit {
                undo: Some(Undo {
                    rate: self.clone(),
                    key: stored,
                    taken: taken.tat,
                    n,
                    params,
                    place: Place::Database,
                }),
            }),
            Ok(Some(taken)) => {
                let wait = gcra::retry_after(taken.tat, taken.now, n, params);
                inner.refusals.remember(&declared.name, &stored, now, wait);
                tracing::debug!(target: "rwfw::limits", { limit.name = %declared.name }, "refused");
                Err(self.limited(Some(wait)))
            }
            Ok(None) => Err(self.limited(None)),
            Err(_) => match declared.fail {
                Fail::Open => self.take_in_memory(stored, n, params),
                Fail::Closed => Err(self.unavailable()),
            },
        }
    }

    fn take_in_memory(&self, stored: String, n: u32, params: Params) -> Result<Hit, Limited> {
        let declared = &self.declared;
        let now = self.limiter.now();
        match self
            .limiter
            .inner
            .memory
            .hit(&declared.name, &stored, now, n, params)
        {
            MemoryHit::Decided(Decision::Allowed { tat }) => Ok(Hit {
                undo: Some(Undo {
                    rate: self.clone(),
                    key: stored,
                    taken: tat,
                    n,
                    params,
                    place: Place::Memory,
                }),
            }),
            MemoryHit::Decided(Decision::Refused { retry_after }) => {
                tracing::debug!(target: "rwfw::limits", { limit.name = %declared.name }, "refused");
                Err(self.limited(Some(retry_after)))
            }
            MemoryHit::Full => match declared.fail {
                Fail::Open => Ok(Hit::none()),
                Fail::Closed => Err(self.limited(Some(1_000_000))),
            },
        }
    }

    fn limited(&self, retry_after_us: Option<i64>) -> Limited {
        Limited {
            name: self.declared.name.clone(),
            retry_after: retry_after_us
                .map(|us| Duration::from_micros(u64::try_from(us.max(0)).unwrap_or(0))),
            unavailable: false,
        }
    }

    fn unavailable(&self) -> Limited {
        Limited {
            name: self.declared.name.clone(),
            retry_after: Some(Duration::from_secs(1)),
            unavailable: true,
        }
    }
}

/// The key of [`Rate::hit_with_ip`]: an address never holds a `|`, so the last one splits it.
fn with_ip(key: &str, ip: &ClientIp) -> String {
    format!("{key}|{}", ip.key().unwrap_or(UNKNOWN_KEY))
}

fn check_key(declared: &Declared, key: &str) {
    if key.is_empty() {
        panic!("rate limit `{}`: the key is empty", declared.name);
    }
}

/// A slot taken by [`Rate::hit`], which [`Hit::undo`] gives back. Dropping it keeps the slot.
pub struct Hit {
    undo: Option<Undo>,
}

struct Undo {
    rate: Rate,
    key: String,
    taken: i64,
    n: u32,
    params: Params,
    place: Place,
}

impl fmt::Debug for Hit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Hit")
            .field("counted", &self.undo.is_some())
            .finish()
    }
}

impl Hit {
    fn none() -> Self {
        Self { undo: None }
    }

    /// Give this hit back, only the part still ahead of the clock: a late undo, after another
    /// hit took a slot, never frees that one.
    pub async fn undo(self) {
        let Some(undo) = self.undo else {
            return;
        };
        let rate = &undo.rate;
        let inner = &rate.limiter.inner;
        let name = &rate.declared.name;
        inner.refusals.forget(name, &undo.key);
        match (undo.place, &inner.store) {
            (Place::Database, Some(store)) => {
                let _ = store
                    .run(
                        DEADLINE,
                        database::undo(store, name, &undo.key, undo.taken, undo.n, undo.params),
                    )
                    .await;
            }
            _ => {
                let now = rate.limiter.now();
                inner
                    .memory
                    .undo(name, &undo.key, undo.taken, now, undo.n, undo.params);
            }
        }
    }
}

/// A refusal of a rate limit. With `?` in a handler it is a 429 with `Retry-After` (a 503 when
/// the database failed and the limit fails closed); in a job, the job waits for it.
#[derive(Debug, Clone)]
pub struct Limited {
    name: String,
    retry_after: Option<Duration>,
    unavailable: bool,
}

impl Limited {
    /// The limit's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// When a hit would pass; `None` when it never does (a weight above the burst).
    pub fn retry_after(&self) -> Option<Duration> {
        self.retry_after
    }

    /// The database failed and the limit fails closed.
    pub fn is_unavailable(&self) -> bool {
        self.unavailable
    }
}

impl fmt::Display for Limited {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.unavailable, self.retry_after) {
            (true, _) => write!(f, "rate limit `{}`: the database is unavailable", self.name),
            (false, None) => write!(
                f,
                "rate limit `{}`: this hit never passes (its weight is above the burst)",
                self.name
            ),
            (false, Some(wait)) => write!(
                f,
                "rate limit `{}` reached; retry in {} s",
                self.name,
                ceil_secs(wait)
            ),
        }
    }
}

impl std::error::Error for Limited {}

/// Whole seconds, rounded up: the number of a `Retry-After`.
pub(crate) fn ceil_secs(duration: Duration) -> u64 {
    let secs = duration.as_secs();
    if duration.subsec_nanos() > 0 {
        secs + 1
    } else {
        secs
    }
}

/// The rows of `rwfw_rate_limits` a key may have, as the commands compute them: as it is,
/// summarized, and with the HMAC of the config's secret, for a limit that may be sensitive.
pub(crate) fn stored_forms(name: &str, key: &str, secret: Option<&[u8]>) -> Vec<String> {
    let subkey = secret.map(subkey);
    let mut forms = vec![
        stored_key(name, key, false, None),
        stored_key(name, key, true, None),
    ];
    if let Some(subkey) = &subkey {
        forms.push(stored_key(name, key, true, Some(subkey)));
    }
    if key.len() <= MAX_KEY && !key.starts_with('#') {
        forms.push(key.to_string());
    }
    forms.sort();
    forms.dedup();
    forms
}

/// The database driver's rows of every limit, for the test helpers.
#[cfg(feature = "testing")]
pub(crate) async fn delete_all(db: &impl ConnectionTrait) -> Result<u64, sea_orm::DbErr> {
    let table = match db.get_database_backend() {
        DatabaseBackend::Sqlite => crate::sql::sql!("rwfw_rate_limits"),
        _ => crate::sql::sql!("public.rwfw_rate_limits"),
    };
    crate::sql::sql!("DELETE FROM {table}").execute(db).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_dot_separated_lower_case_segments() {
        assert!(valid_name("auth.login.ip"));
        assert!(valid_name("asaas"));
        assert!(!valid_name("auth..ip"));
        assert!(!valid_name("auth-login"));
        assert!(!valid_name("Auth"));
        assert!(!valid_name(""));
        assert!(!valid_name(&"a".repeat(101)));
        let error = check_name("rate limit", "billing.limit.ip", false).unwrap_err();
        assert_eq!(
            error.to_string(),
            "rate limit `billing.limit.ip`: the segment `limit` is a config field name; rename it"
        );
        assert!(check_name("rate limit", "rwfw.x", false).is_err());
        assert!(check_name("rate limit", "rwfw.x", true).is_ok());
    }

    #[test]
    fn sensitive_and_long_keys_are_digests() {
        let subkey = subkey(b"secret");
        let hmac = stored_key("auth.login.email", "ana@example.com", true, Some(&subkey));
        assert_eq!(hmac.len(), 43);
        assert_ne!(
            hmac,
            stored_key("auth.login.email", "ana@example.com", true, None)
        );
        // The name is part of it: two limits never share a stored key.
        assert_ne!(
            hmac,
            stored_key(
                "auth.login.email_ip",
                "ana@example.com",
                true,
                Some(&subkey)
            )
        );
        assert_eq!(stored_key("x", "1.2.3.4", false, None), "1.2.3.4");
        let long = "k".repeat(201);
        assert!(stored_key("x", &long, false, None).starts_with('#'));
        // A key that starts with `#` never collides with a summarized one.
        assert!(stored_key("x", "#abc", false, None).starts_with('#'));
        assert_ne!(stored_key("x", "#abc", false, None), "#abc");
        assert!(stored_forms("x", "ana", Some(b"secret")).contains(&hmac_of("x", "ana")));
    }

    fn hmac_of(name: &str, key: &str) -> String {
        stored_key(name, key, true, Some(&subkey(b"secret")))
    }

    #[test]
    fn numbers_out_of_range_are_refused() {
        let ok = |limit, secs, burst| check_numbers("x", limit, Duration::from_secs(secs), burst);
        assert!(ok(20, 60, 20).is_ok());
        assert!(ok(0, 60, 1).is_err());
        assert!(ok(20, 0, 1).is_err());
        assert!(ok(20, 60, 21).is_err());
        assert!(ok(20, 31 * 24 * 3600, 1).is_err());
        assert!(ok(1_000_000, 1, 1).is_ok());
    }

    #[test]
    fn retry_after_rounds_up() {
        assert_eq!(ceil_secs(Duration::from_millis(1)), 1);
        assert_eq!(ceil_secs(Duration::from_secs(3)), 3);
        assert_eq!(ceil_secs(Duration::from_millis(3001)), 4);
    }
}
