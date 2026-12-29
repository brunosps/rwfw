//! Outbound budgets (R21): the calls to a provider, shared by every instance. The guide is
//! `docs/LIMITS.md`.
//!
//! ```rust,ignore
//! let permit = state.budgets.get("asaas").acquire().cost(estimate).await?;
//! let answer = http.post(URL).json(&order).send().await;
//! let outcome = match &answer {
//!     Ok(response) => Outcome::from_parts(response.status(), response.headers()),
//!     Err(_) => Outcome::Failed,
//! };
//! permit.spent(real_cost(&answer)).finish(outcome).await; // before any `?` on the answer
//! ```
//!
//! An acquire passes the controls in order, and a refusal gives back exactly what the steps
//! before it took:
//! 0. without the database: a weight above the burst, or a cost above the cap, never passes;
//! 1. one `SELECT` of the budget's row: the pause, the probe, the rate;
//! 2. the concurrency slot;
//! 3. the reservation of the cost, durably;
//! 4. the rate and the pause, in one upsert (the rate last, so an acquire never gives it back).

pub(crate) mod admin;
pub(crate) mod database;
mod declaration;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::{Future, IntoFuture};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, StatusCode, header::RETRY_AFTER};
use chrono::{DateTime, Utc};
use jiff::tz::TimeZone;
use sea_orm::{DatabaseConnection, DbErr};
use uuid::Uuid;

use crate::clock::Clock;
use crate::jobs::{human, random_unit};
use crate::limits::config::{BudgetOverride, LimitsConfig};
use crate::limits::gcra::{self, Params};
use crate::services::{Store, duration_micros, from_micros, micros};

pub use declaration::{BudgetDeclaration, SpendPeriod};

/// The deadline of a budget's statement; its `lock_timeout` is 1 s.
const DEADLINE: Duration = Duration::from_secs(5);
/// The reservations between two charges of the expired ones.
const CHARGE_EVERY: u64 = 50;
/// The window of this instance's recent refusals.
const RECENT: Duration = Duration::from_secs(60);
/// The most a job refused by the rate is spread.
const MAX_SPREAD: Duration = Duration::from_secs(300);
/// The spread after the start of a spend limit's next period.
const SPEND_SPREAD: Duration = Duration::from_secs(300);
/// The most concurrency slots a budget declares.
const MAX_CONCURRENCY: u32 = 10_000;
const DAY: Duration = Duration::from_secs(86_400);
const MONTH: Duration = Duration::from_secs(30 * 86_400);

// ---------------------------------------------------------------------------------------------
// The declaration, checked at the boot
// ---------------------------------------------------------------------------------------------

/// The numbers the config gave are kept for the tests; the acquire reads `params`.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct RateOf {
    pub(crate) limit: u32,
    pub(crate) period: Duration,
    pub(crate) burst: u32,
    pub(crate) params: Params,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Circuit {
    pub(crate) failures: u32,
    pub(crate) within: Duration,
    pub(crate) open_for: Duration,
}

#[derive(Debug, Clone)]
pub(crate) struct Spend {
    pub(crate) period: SpendPeriod,
    pub(crate) cap: u64,
    pub(crate) tz: TimeZone,
    /// The zone's name, for the tests.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) tz_name: String,
}

/// A budget checked at the boot, with the config's numbers.
#[derive(Debug)]
pub(crate) struct Declared {
    pub(crate) name: String,
    pub(crate) enabled: bool,
    pub(crate) rate: Option<RateOf>,
    pub(crate) default_pause: Duration,
    pub(crate) max_pause: Duration,
    pub(crate) circuit: Option<Circuit>,
    pub(crate) concurrency: Option<u32>,
    pub(crate) lease: Duration,
    pub(crate) spend: Option<Spend>,
    pub(crate) reserve_for: Duration,
}

/// Check the declared budgets and apply `limits.budgets`. `timezone` is `schedule.timezone`,
/// the zone of a spend limit without `.tz(..)`.
pub(crate) fn check(
    budgets: Vec<BudgetDeclaration>,
    config: &LimitsConfig,
    timezone: Option<&str>,
) -> anyhow::Result<Vec<Declared>> {
    budgets
        .into_iter()
        .map(|budget| {
            let over = config.budgets.get(budget.name()).cloned();
            check_one(budget, over.unwrap_or_default(), timezone)
        })
        .collect()
}

fn check_one(
    budget: BudgetDeclaration,
    over: BudgetOverride,
    timezone: Option<&str>,
) -> anyhow::Result<Declared> {
    let name = budget.name().to_string();
    crate::limits::check_name("budget", &name, budget.module() == "rwfw")?;
    let secs = Duration::from_secs;
    let in_range = |value: Duration, max: Duration| value >= secs(1) && value <= max;

    let limit = over.rate.or(budget.rate.map(|(limit, _)| limit));
    let period = over
        .period_secs
        .map(secs)
        .or(budget.rate.map(|(_, period)| period));
    let rate = match (limit, period) {
        (None, None) => None,
        (Some(limit), Some(period)) => {
            let burst = over.burst.or(budget.burst).unwrap_or(1);
            let per_second = f64::from(limit) / period.as_secs_f64();
            if !(1..=1_000_000).contains(&limit)
                || !in_range(period, MONTH)
                || !(1..=limit).contains(&burst)
                || per_second > 1_000_000.0
            {
                anyhow::bail!(
                    "budget `{name}`: the rate must be 1 to 1000000, the period 1 s to 30 days, \
                     the burst 1 to the rate, and at most 1000000 per second"
                );
            }
            Some(RateOf {
                limit,
                period,
                burst,
                params: Params::new(limit, duration_micros(period), burst),
            })
        }
        _ => anyhow::bail!("limits.budgets.{name}: a rate needs both rate and period_secs"),
    };
    if rate.is_none() && (over.burst.is_some() || budget.burst.is_some()) {
        anyhow::bail!("budget `{name}`: a burst needs a rate");
    }

    let concurrency = over.concurrency.or(budget.concurrency);
    if concurrency.is_some_and(|n| !(1..=MAX_CONCURRENCY).contains(&n)) {
        anyhow::bail!("budget `{name}`: the concurrency must be 1 to {MAX_CONCURRENCY}");
    }
    let lease = over.lease_secs.map_or(budget.lease, secs);
    if !in_range(lease, DAY) {
        anyhow::bail!("budget `{name}`: the lease must be 1 s to 1 day");
    }

    let declared_circuit = budget.circuit;
    let failures = over
        .circuit_failures
        .or(declared_circuit.map(|circuit| circuit.0));
    let within = over
        .circuit_within_secs
        .map(secs)
        .or(declared_circuit.map(|circuit| circuit.1));
    let open_for = over
        .circuit_open_secs
        .map(secs)
        .or(declared_circuit.map(|circuit| circuit.2));
    let circuit = match (failures, within, open_for) {
        (None, None, None) => None,
        (Some(failures), Some(within), Some(open_for)) => {
            if !(1..=1000).contains(&failures)
                || !in_range(within, MONTH)
                || !in_range(open_for, DAY)
            {
                anyhow::bail!(
                    "budget `{name}`: the circuit needs 1 to 1000 failures, a window of 1 s to 30 \
                     days and an opening of 1 s to 1 day"
                );
            }
            Some(Circuit {
                failures,
                within,
                open_for,
            })
        }
        _ => anyhow::bail!(
            "limits.budgets.{name}: a circuit needs circuit_failures, circuit_within_secs and \
             circuit_open_secs"
        ),
    };

    let spend = match (over.spend_per_day, over.spend_per_month) {
        (Some(_), Some(_)) => {
            anyhow::bail!("limits.budgets.{name}: set spend_per_day or spend_per_month, not both")
        }
        (Some(cap), None) => Some((SpendPeriod::Day, cap)),
        (None, Some(cap)) => Some((SpendPeriod::Month, cap)),
        (None, None) => budget.spend,
    };
    let zone_name = over.tz.clone().or(budget.tz.clone());
    let zone = match &zone_name {
        Some(zone) => Some(
            crate::schedule::when::zone(zone)
                .ok_or_else(|| anyhow::anyhow!("budget `{name}`: unknown time zone `{zone}`"))?,
        ),
        None => None,
    };
    let spend = match spend {
        None => None,
        Some((period, cap)) => {
            if cap == 0 || i64::try_from(cap).is_err() {
                anyhow::bail!("budget `{name}`: the spend limit must be 1 to {}", i64::MAX);
            }
            let zone = match zone {
                Some(zone) => zone,
                None => match timezone {
                    Some(zone) => crate::schedule::when::zone(zone).ok_or_else(|| {
                        anyhow::anyhow!("budget `{name}`: unknown time zone `{zone}`")
                    })?,
                    None => anyhow::bail!(
                        "budget `{name}`: a spend limit needs a time zone: add .tz(..) or set \
                         schedule.timezone (.tz(\"UTC\") for UTC)"
                    ),
                },
            };
            Some(Spend {
                period,
                cap,
                tz: zone.0,
                tz_name: zone.1,
            })
        }
    };
    let reserve_for = over.reserve_for_secs.map_or(budget.reserve_for, secs);
    if !in_range(reserve_for, MONTH) {
        anyhow::bail!("budget `{name}`: reserve_for must be 1 s to 30 days");
    }
    let default_pause = over.default_pause_secs.map_or(budget.default_pause, secs);
    let max_pause = over.max_pause_secs.map_or(budget.max_pause, secs);
    if !in_range(default_pause, DAY) || !in_range(max_pause, DAY) {
        anyhow::bail!("budget `{name}`: the pauses must be 1 s to 1 day");
    }
    if rate.is_none() && concurrency.is_none() && circuit.is_none() && spend.is_none() {
        anyhow::bail!(
            "budget `{name}`: declare at least one of rate, concurrency, circuit or spend"
        );
    }
    Ok(Declared {
        name,
        enabled: over.enabled.unwrap_or(true),
        rate,
        default_pause,
        max_pause,
        circuit,
        concurrency,
        lease,
        spend,
        reserve_for,
    })
}

// ---------------------------------------------------------------------------------------------
// `state.budgets`
// ---------------------------------------------------------------------------------------------

/// `state.budgets`: the outbound budgets of the app, always in the database.
#[derive(Clone)]
pub struct Budgets {
    inner: Arc<Inner>,
}

struct Inner {
    budgets: HashMap<String, Arc<Declared>>,
    store: Store,
    clock: Clock,
    recent: Mutex<HashMap<String, Recent>>,
    /// `(name, partition, period)` of the spend limits already logged as reached; cleared when
    /// it holds 10 000.
    spend_warned: Mutex<HashSet<(String, String, String)>>,
    reservations: AtomicU64,
    charging: AtomicBool,
    /// The tasks of the budgets running in the background: a dropped guard or permit, a
    /// detached step (`TestBudgets::show` waits for them).
    in_flight: AtomicUsize,
}

/// One background task of the budgets, counted while it lives.
struct InFlight(Arc<Inner>);

impl InFlight {
    fn of(budgets: &Budgets) -> Self {
        budgets.inner.in_flight.fetch_add(1, Ordering::SeqCst);
        Self(budgets.inner.clone())
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What this instance saw of a budget lately: the refusals of the last minute and how long a
/// permit lives, for the `retry_at` of a refusal by concurrency and the spread of the jobs.
#[derive(Default)]
struct Recent {
    since: Option<Instant>,
    refusals: u32,
    mean_secs: Option<f64>,
}

impl fmt::Debug for Budgets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Budgets")
            .field("budgets", &self.inner.budgets.len())
            .finish_non_exhaustive()
    }
}

impl Budgets {
    /// The budgets of `build_app`: `db` is the services' pool.
    pub(crate) fn new(declared: Vec<Declared>, db: &DatabaseConnection, clock: Clock) -> Self {
        Self {
            inner: Arc::new(Inner {
                budgets: declared
                    .into_iter()
                    .map(|declared| (declared.name.clone(), Arc::new(declared)))
                    .collect(),
                store: Store::new(
                    db.clone(),
                    clock.clone(),
                    "budgets",
                    "refuse every call (Unavailable)",
                ),
                clock,
                recent: Mutex::new(HashMap::new()),
                spend_warned: Mutex::new(HashSet::new()),
                reservations: AtomicU64::new(0),
                charging: AtomicBool::new(false),
                in_flight: AtomicUsize::new(0),
            }),
        }
    }

    /// No task of the budgets runs in the background.
    #[cfg(feature = "testing")]
    pub(crate) fn idle(&self) -> bool {
        self.inner.in_flight.load(Ordering::SeqCst) == 0
    }

    /// The budget `name`. A name nobody declared is a programming error: it panics.
    pub fn get(&self, name: &str) -> Budget {
        self.try_get(name).unwrap_or_else(|| {
            panic!(
                "budget `{name}` is not declared: declare it in a module's `limits` or in \
                 `RwfwApp::limits`"
            )
        })
    }

    /// The budget `name`, if it is declared.
    pub fn try_get(&self, name: &str) -> Option<Budget> {
        self.inner.budgets.get(name).map(|declared| Budget {
            budgets: self.clone(),
            declared: declared.clone(),
        })
    }

    /// The names of the declared budgets, in order.
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.inner.budgets.keys().cloned().collect();
        names.sort();
        names
    }

    /// Whether the database failed less than 5 s ago.
    pub fn failing(&self) -> bool {
        self.inner.store.failing()
    }

    /// `/health`'s `budgets`.
    pub(crate) fn health(&self) -> serde_json::Value {
        serde_json::json!({ "failing": self.failing() })
    }

    pub(crate) fn store(&self) -> &Store {
        &self.inner.store
    }

    /// Take a permit of each budget, in the order of their names; a refusal gives back the ones
    /// taken. With a `max_wait` (the longest of the acquires'), it gives everything back before
    /// it waits, so two `acquire_all` in different orders never hold one slot each.
    pub async fn acquire_all(
        &self,
        acquires: impl IntoIterator<Item = Acquire>,
    ) -> Result<Permits, Refused> {
        let mut acquires: Vec<Acquire> = acquires.into_iter().collect();
        for acquire in &acquires {
            acquire.check_cost();
        }
        acquires.sort_by(|a, b| {
            (a.budget.name(), a.partition.as_str()).cmp(&(b.budget.name(), b.partition.as_str()))
        });
        let max_wait = if self.inner.clock.is_controlled() {
            None
        } else {
            acquires.iter().filter_map(|acquire| acquire.max_wait).max()
        };
        let deadline = max_wait.map(deadline_of);
        loop {
            let mut taken = Vec::with_capacity(acquires.len());
            let mut refusal = None;
            for acquire in &acquires {
                match acquire.take_detached(0).await {
                    Ok(one) => taken.push(one),
                    Err(refused) => {
                        refusal = Some(refused);
                        break;
                    }
                }
            }
            let Some(refused) = refusal else {
                return Ok(Permits {
                    permits: taken
                        .into_iter()
                        .map(|taken| {
                            let renewal = Renewal::start(&taken.parts);
                            Permit::new(taken, renewal)
                        })
                        .collect(),
                });
            };
            for one in taken.into_iter().rev() {
                one.undo().await;
            }
            match self.wait_within(&refused, deadline) {
                Some(wait) => tokio::time::sleep(wait).await,
                None => return Err(refused),
            }
        }
    }

    /// How long to sleep before trying again, when the refusal waits and its time falls before
    /// the deadline.
    fn wait_within(&self, refused: &Refused, deadline: Option<Instant>) -> Option<Duration> {
        let deadline = deadline?;
        if !refused.reason.waits() {
            return None;
        }
        let wait = refused.wait_from(self.inner.clock.now())?;
        (Instant::now().checked_add(wait)? <= deadline)
            .then_some(wait.max(Duration::from_millis(10)))
    }

    /// One round of the cleanup (the worker's maintenance): a batch of the expired
    /// reservations charged, then a batch of the old periods, the free slots and the idle
    /// partitions. `(deleted, done)`.
    pub(crate) async fn maintain(&self) -> anyhow::Result<(u64, bool)> {
        let store = &self.inner.store;
        let charged = store
            .background(DEADLINE, retry_deadlock(|| database::charge_expired(store)))
            .await?;
        let (pruned, done) = store
            .background(Duration::from_secs(2), database::prune(store))
            .await?;
        Ok((charged + pruned, done && charged < 500))
    }

    /// Charge the expired reservations at their estimate, a batch of 500 (`maintain`).
    pub(crate) async fn charge_expired(&self) -> Result<u64, DbErr> {
        let store = &self.inner.store;
        retry_deadlock(|| database::charge_expired(store)).await
    }

    /// One reservation more: every ~50, the expired ones are charged in the background (not
    /// under a controlled clock, which a test moves by hand).
    fn reserved(&self) {
        let count = self.inner.reservations.fetch_add(1, Ordering::Relaxed) + 1;
        if !count.is_multiple_of(CHARGE_EVERY) || self.inner.clock.is_controlled() {
            return;
        }
        if self.inner.charging.swap(true, Ordering::AcqRel) {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.inner.charging.store(false, Ordering::Release);
            return;
        };
        let budgets = self.clone();
        let clock = self.inner.clock.clone();
        let flight = InFlight::of(self);
        handle.spawn(clock.scope(async move {
            let _flight = flight;
            let _ = tokio::time::timeout(DEADLINE, budgets.charge_expired()).await;
            budgets.inner.charging.store(false, Ordering::Release);
        }));
    }

    /// One refusal more of `name` in this instance; how many in the last minute.
    fn refused(&self, name: &str) -> u32 {
        let mut recent = self.inner.recent.lock().unwrap_or_else(|e| e.into_inner());
        let entry = recent.entry(name.to_string()).or_default();
        let now = Instant::now();
        if entry
            .since
            .is_none_or(|since| now.duration_since(since) >= RECENT)
        {
            entry.since = Some(now);
            entry.refusals = 0;
        }
        entry.refusals = entry.refusals.saturating_add(1);
        entry.refusals
    }

    /// A permit of `name` lived `secs`.
    fn held(&self, name: &str, secs: f64) {
        let mut recent = self.inner.recent.lock().unwrap_or_else(|e| e.into_inner());
        let entry = recent.entry(name.to_string()).or_default();
        entry.mean_secs = Some(match entry.mean_secs {
            Some(mean) => 0.8 * mean + 0.2 * secs,
            None => secs,
        });
    }

    fn mean_secs(&self, name: &str) -> f64 {
        let recent = self.inner.recent.lock().unwrap_or_else(|e| e.into_inner());
        recent
            .get(name)
            .and_then(|entry| entry.mean_secs)
            .unwrap_or(1.0)
    }
}

/// A declared budget, from [`Budgets::get`].
#[derive(Clone)]
pub struct Budget {
    budgets: Budgets,
    declared: Arc<Declared>,
}

impl fmt::Debug for Budget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Budget")
            .field("name", &self.declared.name)
            .finish_non_exhaustive()
    }
}

impl Budget {
    pub fn name(&self) -> &str {
        &self.declared.name
    }

    /// A permit to call the provider once. Await it; set `.cost(..)` first when the budget has
    /// a spend limit.
    pub fn acquire(&self) -> Acquire {
        Acquire {
            budget: self.clone(),
            cost: None,
            weight: 1,
            partition: String::new(),
            max_wait: None,
        }
    }

    fn store(&self) -> &Store {
        &self.budgets.inner.store
    }

    fn refusal(&self, reason: Reason, retry_at: Option<DateTime<Utc>>) -> Refused {
        Refused {
            name: self.declared.name.clone(),
            reason,
            retry_at,
            spread: Duration::ZERO,
        }
    }

    fn unavailable(&self) -> Refused {
        self.refusal(Reason::Unavailable, None)
    }

    /// The pause, the probe or the rate that refuses a weight of `weight` in this row, if one
    /// does; `extra_us` widens the rate's tolerance for a `max_wait`.
    fn blocked(&self, state: &database::State, weight: u32, extra_us: i64) -> Option<Refused> {
        let now = state.now;
        let circuit = state.pause_reason.as_deref() == Some("circuit");
        if let Some(until) = state.paused_until
            && until > now
        {
            let reason = if circuit {
                Reason::Circuit
            } else {
                Reason::Paused
            };
            return Some(self.refused_now(reason, Some(from_micros(until))));
        }
        if self.declared.circuit.is_some()
            && circuit
            && let Some(until) = state.probe_until
            && until > now
        {
            return Some(self.refused_now(Reason::Circuit, Some(from_micros(until))));
        }
        if let Some(rate) = &self.declared.rate
            && weight > 0
        {
            let params = rate.params;
            let base = state.tat.unwrap_or(now).max(now);
            let next = base.saturating_add(params.cost(weight));
            if next
                > now
                    .saturating_add(params.tolerance())
                    .saturating_add(extra_us)
            {
                let wait = gcra::retry_after(base, now, weight, params);
                return Some(self.refused_now(Reason::Rate, Some(from_micros(now + wait))));
            }
        }
        None
    }

    /// A refusal counted in this instance's recent ones, with the spread of a job refused by
    /// the rate.
    fn refused_now(&self, reason: Reason, retry_at: Option<DateTime<Utc>>) -> Refused {
        let recent = self.budgets.refused(&self.declared.name);
        let mut refused = self.refusal(reason, retry_at);
        if reason == Reason::Rate
            && let Some(rate) = &self.declared.rate
        {
            let interval = Duration::from_micros(rate.params.interval.max(0) as u64);
            refused.spread = interval.saturating_mul(recent).min(MAX_SPREAD);
        }
        refused
    }

    /// A refusal by concurrency: back after the mean life of a permit × the recent refusals ÷
    /// the slots, ±50%, between 1 s and 60 s.
    fn concurrency_refused(&self, slots: u32) -> Refused {
        let recent = self.budgets.refused(&self.declared.name);
        let mean = self.budgets.mean_secs(&self.declared.name);
        let secs = mean * f64::from(recent) / f64::from(slots.max(1));
        let secs = (secs * (0.5 + random_unit())).clamp(1.0, 60.0);
        let at =
            self.budgets.inner.clock.now() + chrono::Duration::milliseconds((secs * 1000.0) as i64);
        self.refusal(Reason::Concurrency, Some(at))
    }

    /// Log once per period that the spend limit was reached, with the numbers.
    async fn warn_spend(&self, partition: &str, period: &str, spend: &Spend) {
        let first = {
            let mut warned = self
                .budgets
                .inner
                .spend_warned
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if warned.len() >= 10_000 {
                warned.clear();
            }
            warned.insert((
                self.declared.name.clone(),
                partition.to_string(),
                period.to_string(),
            ))
        };
        if !first {
            return;
        }
        let store = self.store();
        let (spent, reserved) = quiet(database::spend_of(
            store,
            &self.declared.name,
            partition,
            period,
        ))
        .await
        .and_then(Result::ok)
        .unwrap_or_default();
        tracing::warn!(
            target: "rwfw::budget",
            { budget.name = %self.declared.name },
            "budget `{}`: spend limit reached for {period} ({} of {}, {reserved} reserved)",
            self.declared.name,
            spent,
            spend.cap
        );
    }

    /// Settle a reservation at `amount`; one that expired and was charged at its estimate adds
    /// only the difference.
    async fn settle(&self, partition: &str, reservation: &Reservation, amount: i64) {
        let store = self.store();
        let name = &self.declared.name;
        match quiet(retry_deadlock(|| {
            database::settle(store, reservation.id, amount)
        }))
        .await
        {
            Some(Ok(true)) => {}
            Some(Ok(false)) => {
                let extra = (amount - reservation.estimate).max(0);
                if extra > 0 {
                    let _ = quiet(retry_deadlock(|| {
                        database::charge(store, name, partition, &reservation.period, extra)
                    }))
                    .await;
                }
                tracing::warn!(
                    target: "rwfw::budget",
                    { budget.name = %name },
                    "budget `{name}`: settled {amount} after the reservation expired; charged \
                     the difference"
                );
            }
            // The database failed: the reservation is charged at its estimate when it expires.
            _ => {}
        }
    }

    /// Pause the budget for `asked`, cut to `max_pause`. A probe that got this answer gives the
    /// probe back: the next acquire after the pause probes again.
    async fn pause(&self, parts: &Parts, asked: Duration) {
        let partition = parts.partition.as_str();
        let declared = &self.declared;
        let name = &declared.name;
        let pause = asked.min(declared.max_pause);
        if asked > declared.max_pause {
            tracing::warn!(
                target: "rwfw::budget",
                { budget.name = %name },
                "budget `{name}`: Retry-After {} cut to max_pause {}",
                human(asked),
                human(declared.max_pause)
            );
        }
        let store = self.store();
        if let Some(Ok(until)) = quiet(database::pause(
            store,
            name,
            partition,
            duration_micros(pause),
        ))
        .await
        {
            tracing::warn!(
                target: "rwfw::budget",
                { budget.name = %name },
                "budget `{name}` paused until {}: the provider asked to wait {}",
                from_micros(until).to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                human(asked)
            );
        }
        if parts.probe {
            let _ = quiet(database::give_back(
                store,
                name,
                partition,
                None,
                Some(parts.holder),
            ))
            .await;
        }
    }

    /// Free a permit's slot, unless its lease was lost: then another holds it.
    async fn release(&self, parts: &Parts, lost: &AtomicBool) {
        let Some(slot) = parts.slot else {
            return;
        };
        let name = &self.declared.name;
        let freed = if lost.load(Ordering::Acquire) {
            Some(Ok(false))
        } else {
            quiet(database::release_slot(
                self.store(),
                name,
                &parts.partition,
                slot,
                parts.holder,
            ))
            .await
        };
        if let Some(Ok(false)) = freed {
            tracing::warn!(
                target: "rwfw::budget",
                { budget.name = %name },
                "the lease of budget `{name}` expired before finish"
            );
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The acquire
// ---------------------------------------------------------------------------------------------

/// What [`Budget::acquire`] gives: set the cost, the weight, the partition or the wait, then
/// await it.
#[must_use = "an acquire takes nothing until it is awaited"]
#[derive(Clone)]
pub struct Acquire {
    budget: Budget,
    cost: Option<u64>,
    weight: u32,
    partition: String,
    max_wait: Option<Duration>,
}

impl fmt::Debug for Acquire {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Acquire")
            .field("budget", &self.budget.declared.name)
            .field("cost", &self.cost)
            .field("weight", &self.weight)
            .finish_non_exhaustive()
    }
}

impl Acquire {
    /// The estimate to reserve from the spend limit; required when the budget has one.
    pub fn cost(mut self, estimate: u64) -> Self {
        self.cost = Some(estimate);
        self
    }

    /// How many slots of the rate this call takes (1 by default).
    pub fn weight(mut self, weight: u32) -> Self {
        self.weight = weight;
        self
    }

    /// A row of each control of its own for this key: the tenant, the customer.
    pub fn partition(mut self, key: impl AsRef<str>) -> Self {
        let key = key.as_ref();
        self.partition = crate::limits::stored_key(&self.budget.declared.name, key, false, None);
        self
    }

    /// Wait in this process up to `wait` for the rate, a pause, the circuit or a slot, instead
    /// of a refusal (30 days at most). Never under a controlled clock.
    pub fn max_wait(mut self, wait: Duration) -> Self {
        self.max_wait = Some(wait);
        self
    }

    fn check_cost(&self) {
        if self.budget.declared.spend.is_some() && self.cost.is_none() {
            panic!(
                "budget `{}` has a spend limit: acquire() needs .cost(estimate)",
                self.budget.declared.name
            );
        }
    }

    async fn run(self) -> Result<Permit, Refused> {
        self.check_cost();
        let budgets = &self.budget.budgets;
        let max_wait = if budgets.inner.clock.is_controlled() {
            None
        } else {
            self.max_wait
        };
        let deadline = max_wait.map(deadline_of);
        loop {
            let extra_us = deadline.map_or(0, |deadline| {
                duration_micros(deadline.saturating_duration_since(Instant::now()))
            });
            match self.take_detached(extra_us).await {
                Ok(taken) => {
                    // The slot's lease is renewed from now: a sleep for the rate below may last
                    // longer than it.
                    let renewal = Renewal::start(&taken.parts);
                    if taken.ready_in > Duration::ZERO {
                        // The rate's slot is ahead, within the wait: sleep until it, holding
                        // the guard, which gives everything back if this is dropped.
                        tokio::time::sleep(taken.ready_in).await;
                    }
                    return Ok(Permit::new(taken, renewal));
                }
                Err(refused) => match budgets.wait_within(&refused, deadline) {
                    Some(wait) => tokio::time::sleep(wait).await,
                    None => return Err(refused),
                },
            }
        }
    }

    /// [`take`](Self::take) in a task of its own. A statement already sent finishes on the
    /// server even when the caller's future is dropped, after a guard in that future would have
    /// given back what it knew of: the task instead sees the steps through and gives back what
    /// they took when nobody is left to receive it.
    async fn take_detached(&self, extra_us: i64) -> Result<Taken, Refused> {
        let acquire = self.clone();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let clock = self.budget.budgets.inner.clock.clone();
        let flight = InFlight::of(&self.budget.budgets);
        tokio::spawn(crate::trace::carry(clock.scope(async move {
            let _flight = flight;
            let result = acquire.take(extra_us).await;
            if let Err(Ok(taken)) = sender.send(result) {
                taken.undo().await;
            }
        })));
        receiver
            .await
            .unwrap_or_else(|_| Err(self.budget.unavailable()))
    }

    /// The four steps, once.
    async fn take(&self, extra_us: i64) -> Result<Taken, Refused> {
        let budget = &self.budget;
        let declared = &budget.declared;
        let mut taken = Taken::new(budget.clone(), self.partition.clone());
        if !declared.enabled {
            return Ok(taken);
        }
        let name = declared.name.as_str();
        let partition = self.partition.as_str();
        let weight = self.weight;
        let cost = self.cost.unwrap_or(0);
        let store = budget.store();
        let lease_us = duration_micros(declared.lease);

        // 0. Without the database.
        if let Some(rate) = &declared.rate
            && i64::from(weight) > rate.params.burst
        {
            return Err(budget.refusal(Reason::Impossible, None));
        }
        if let Some(spend) = &declared.spend
            && cost > spend.cap
        {
            return Err(budget.refusal(Reason::Impossible, None));
        }

        // 1. The pause, the probe and the rate, without writing.
        let state = store
            .run(DEADLINE, database::read(store, name, partition))
            .await
            .map_err(|_| budget.unavailable())?;
        if let Some(refused) = budget.blocked(&state, weight, extra_us) {
            return Err(refused);
        }

        // 2. The concurrency slot.
        if let Some(slots) = declared.concurrency {
            let take =
                || database::take_slot(store, name, partition, slots, taken.parts.holder, lease_us);
            let mut slot = store.run(DEADLINE, take()).await;
            if let Ok(None) = slot {
                slot = match store
                    .run(
                        DEADLINE,
                        database::ensure_slots(store, name, partition, slots),
                    )
                    .await
                {
                    Ok(true) => store.run(DEADLINE, take()).await,
                    Ok(false) => Ok(None),
                    Err(error) => Err(error),
                };
            }
            match slot {
                Ok(Some(slot)) => taken.parts.slot = Some(slot),
                Ok(None) => {
                    taken.undo().await;
                    return Err(budget.concurrency_refused(slots));
                }
                Err(_) => {
                    // The statement may have taken a slot after the deadline: free it by holder.
                    taken.parts.slot_unknown = true;
                    taken.undo().await;
                    return Err(budget.unavailable());
                }
            }
        }

        // 3. The reservation of the cost.
        if let Some(spend) = &declared.spend {
            let now = budget.budgets.inner.clock.now();
            let (period, next) = period_of(now, spend);
            let id = Uuid::new_v4();
            let amount = i64::try_from(cost).unwrap_or(i64::MAX);
            let cap = i64::try_from(spend.cap).unwrap_or(i64::MAX);
            let expires = micros(now).saturating_add(duration_micros(declared.reserve_for));
            let reserved = store
                .run(
                    DEADLINE,
                    retry_deadlock(|| {
                        database::reserve(store, name, partition, &period, amount, cap, id, expires)
                    }),
                )
                .await;
            match reserved {
                Ok(true) => {
                    taken.parts.reservation = Some(Reservation {
                        id,
                        period,
                        estimate: amount,
                    });
                    budget.budgets.reserved();
                }
                Ok(false) => {
                    taken.undo().await;
                    budget.warn_spend(partition, &period, spend).await;
                    budget.budgets.refused(name);
                    let spread = SPEND_SPREAD.mul_f64(random_unit());
                    let retry_at = next.map(|next| {
                        next + chrono::Duration::milliseconds(spread.as_millis() as i64)
                    });
                    return Err(budget.refusal(Reason::Spend, retry_at));
                }
                Err(_) => {
                    // The reservation may have gone in after the deadline: give it back by id.
                    taken.parts.reservation = Some(Reservation {
                        id,
                        period,
                        estimate: amount,
                    });
                    taken.undo().await;
                    return Err(budget.unavailable());
                }
            }
        }

        // 4. The rate and the pause, in one upsert; the probe when the circuit's pause ended.
        let rate = declared.rate.filter(|_| weight > 0);
        let may_probe =
            declared.circuit.is_some() && state.pause_reason.as_deref() == Some("circuit");
        if rate.is_some() || may_probe {
            let rate_of = rate.map(|rate| (weight, rate.params));
            match store
                .run(
                    DEADLINE,
                    database::take_rate(
                        store,
                        name,
                        partition,
                        rate_of,
                        extra_us,
                        lease_us,
                        declared.circuit.is_some(),
                        taken.parts.holder,
                    ),
                )
                .await
            {
                Ok(done) if done.allowed => {
                    let state = done.state;
                    taken.parts.probe = declared.circuit.is_some()
                        && state.pause_reason.as_deref() == Some("circuit");
                    if let Some(rate) = rate {
                        let tat = state.tat.unwrap_or(state.now);
                        taken.parts.rate = Some((weight, rate.params, tat));
                        let ready = tat - rate.params.tolerance();
                        if ready > state.now {
                            taken.ready_in = Duration::from_micros((ready - state.now) as u64);
                        }
                    }
                }
                Ok(done) => {
                    taken.undo().await;
                    return Err(budget.blocked(&done.state, weight, 0).unwrap_or_else(|| {
                        budget.refused_now(
                            Reason::Rate,
                            Some(from_micros(done.state.now) + chrono::Duration::seconds(1)),
                        )
                    }));
                }
                Err(_) => {
                    taken.undo().await;
                    return Err(budget.unavailable());
                }
            }
        }
        Ok(taken)
    }
}

impl IntoFuture for Acquire {
    type Output = Result<Permit, Refused>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.run())
    }
}

/// A reservation of the spend limit, by its id.
#[derive(Debug, Clone)]
struct Reservation {
    id: Uuid,
    period: String,
    estimate: i64,
}

/// What an acquire took, which the guard and the permit give back.
#[derive(Clone)]
struct Parts {
    budget: Budget,
    partition: String,
    holder: Uuid,
    slot: Option<i32>,
    reservation: Option<Reservation>,
    /// The weight, the numbers and the `tat` this acquire set.
    rate: Option<(u32, Params, i64)>,
    probe: bool,
    /// Step 2 got no answer in time: a slot may be held by this holder.
    slot_unknown: bool,
}

impl Parts {
    fn holds(&self) -> bool {
        self.slot.is_some()
            || self.slot_unknown
            || self.reservation.is_some()
            || self.rate.is_some()
            || self.probe
    }

    /// Give back exactly what was taken: the part of the rate's slot still ahead of the clock
    /// and the probe, the reservation by its id, and last the slot by its holder (so a free
    /// slot means the rest is back too).
    async fn give_back(&self) {
        let budget = &self.budget;
        let store = budget.store();
        let name = budget.declared.name.as_str();
        if self.rate.is_some() || self.probe {
            let _ = quiet(database::give_back(
                store,
                name,
                &self.partition,
                self.rate,
                self.probe.then_some(self.holder),
            ))
            .await;
        }
        if let Some(reservation) = &self.reservation {
            let _ = quiet(retry_deadlock(|| {
                database::settle(store, reservation.id, 0)
            }))
            .await;
        }
        if let Some(slot) = self.slot {
            let _ = quiet(database::release_slot(
                store,
                name,
                &self.partition,
                slot,
                self.holder,
            ))
            .await;
        } else if self.slot_unknown {
            let _ = quiet(database::release_holder(
                store,
                name,
                &self.partition,
                self.holder,
            ))
            .await;
        }
    }

    /// Run `work` in a task of its own, on the budget's clock, and wait for it: a caller dropped
    /// part-way (a `timeout`, a job aborted, a client gone) leaves it to finish, so a slot or a
    /// reservation is never left behind half given back.
    async fn detached(&self, work: impl Future<Output = ()> + Send + 'static) {
        let clock = self.budget.budgets.inner.clock.clone();
        let flight = InFlight::of(&self.budget.budgets);
        let _ = tokio::spawn(crate::trace::carry(clock.scope(async move {
            let _flight = flight;
            work.await;
        })))
        .await;
    }
}

/// The guard of an acquire: dropped before it becomes a [`Permit`] (a `timeout` around the
/// acquire, a client that closed the connection, the wait of a `max_wait`), it gives everything
/// back in a background task on the acquire's clock. Without it, a slot would stay taken until
/// its lease and a reservation until it expires.
struct Taken {
    parts: Parts,
    /// How long until the rate's slot, when a `max_wait` took one ahead.
    ready_in: Duration,
    armed: bool,
}

impl Taken {
    fn new(budget: Budget, partition: String) -> Self {
        Self {
            parts: Parts {
                budget,
                partition,
                holder: Uuid::new_v4(),
                slot: None,
                reservation: None,
                rate: None,
                probe: false,
                slot_unknown: false,
            },
            ready_in: Duration::ZERO,
            armed: true,
        }
    }

    async fn undo(mut self) {
        self.armed = false;
        if self.parts.holds() {
            let parts = self.parts.clone();
            self.parts
                .detached(async move { parts.give_back().await })
                .await;
        }
    }
}

impl Drop for Taken {
    fn drop(&mut self) {
        if !self.armed || !self.parts.holds() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let parts = self.parts.clone();
        let clock = parts.budget.budgets.inner.clock.clone();
        let flight = InFlight::of(&parts.budget.budgets);
        handle.spawn(clock.scope(async move {
            let _flight = flight;
            parts.give_back().await;
        }));
    }
}

// ---------------------------------------------------------------------------------------------
// The permit
// ---------------------------------------------------------------------------------------------

/// A permit to call the provider once. End it with [`finish`](Permit::finish), or
/// [`cancel`](Permit::cancel) when the call did not happen. Dropped without either, it charges
/// the estimate and frees the slot, and leaves the circuit alone.
pub struct Permit {
    parts: Option<Parts>,
    spent: Option<u64>,
    renewal: Renewal,
    started: Instant,
}

impl fmt::Debug for Permit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Permit")
            .field(
                "budget",
                &self
                    .parts
                    .as_ref()
                    .map(|parts| parts.budget.name().to_string()),
            )
            .field("spent", &self.spent)
            .finish_non_exhaustive()
    }
}

impl Permit {
    fn new(mut taken: Taken, renewal: Renewal) -> Self {
        taken.armed = false;
        Self {
            parts: Some(taken.parts.clone()),
            spent: None,
            renewal,
            started: Instant::now(),
        }
    }

    /// The budget's name.
    pub fn budget(&self) -> Option<&str> {
        self.parts.as_ref().map(|parts| parts.budget.name())
    }

    /// Whether this permit is the circuit's probe: its outcome closes or reopens it.
    pub fn is_probe(&self) -> bool {
        self.parts.as_ref().is_some_and(|parts| parts.probe)
    }

    /// The real cost, settled by `finish`; without it, the estimate.
    pub fn spent(mut self, cost: u64) -> Self {
        self.spent = Some(cost);
        self
    }

    /// End the permit with what the provider answered: the cost is settled, `Ok` resets the
    /// failures (and closes the circuit after the probe), `Failed` counts one, `RetryAfter`
    /// pauses the budget for every instance; the slot is freed.
    pub async fn finish(mut self, outcome: Outcome) {
        let Some(parts) = self.parts.take() else {
            return;
        };
        self.renewal.stop();
        let (spent, lost, started) = (self.spent, self.renewal.lost.clone(), self.started);
        let detached = parts.clone();
        detached
            .detached(finish(parts, spent, lost, started, outcome))
            .await;
    }

    /// The call did not happen: give back the slot, the reservation (if it has not expired),
    /// the part of the rate's slot still ahead of the clock, and the probe.
    pub async fn cancel(mut self) {
        let Some(parts) = self.parts.take() else {
            return;
        };
        self.renewal.stop();
        let detached = parts.clone();
        detached
            .detached(async move { parts.give_back().await })
            .await;
    }
}

/// The work of [`Permit::finish`], in a task of its own.
async fn finish(
    parts: Parts,
    spent: Option<u64>,
    lost: Arc<AtomicBool>,
    started: Instant,
    outcome: Outcome,
) {
    {
        let budget = &parts.budget;
        let declared = &budget.declared;
        if !declared.enabled {
            return;
        }
        let name = declared.name.as_str();
        let store = budget.store();
        budget.budgets.held(name, started.elapsed().as_secs_f64());
        if let Some(reservation) = &parts.reservation {
            let amount = spent.map_or(reservation.estimate, |spent| {
                i64::try_from(spent).unwrap_or(i64::MAX)
            });
            budget.settle(&parts.partition, reservation, amount).await;
        }
        match outcome {
            Outcome::Ok => {
                if (declared.circuit.is_some() || parts.probe)
                    && let Some(Ok(true)) = quiet(database::succeed(
                        store,
                        name,
                        &parts.partition,
                        parts.probe,
                    ))
                    .await
                    && parts.probe
                {
                    tracing::info!(
                        target: "rwfw::budget",
                        { budget.name = %name },
                        "budget `{name}`: the probe succeeded; the circuit is closed"
                    );
                }
            }
            Outcome::Failed => {
                if let Some(circuit) = declared.circuit {
                    let open_us = duration_micros(circuit.open_for);
                    if let Some(Ok(state)) = quiet(database::fail(
                        store,
                        name,
                        &parts.partition,
                        circuit.failures,
                        duration_micros(circuit.within),
                        open_us,
                        parts.probe,
                    ))
                    .await
                        && state.failures == 0
                        && state.pause_reason.as_deref() == Some("circuit")
                        && state.paused_until >= Some(state.now + open_us)
                    {
                        if parts.probe {
                            tracing::warn!(
                                target: "rwfw::budget",
                                { budget.name = %name },
                                "budget `{name}`: the probe failed; circuit open for {}",
                                human(circuit.open_for)
                            );
                        } else {
                            tracing::warn!(
                                target: "rwfw::budget",
                                { budget.name = %name },
                                "budget `{name}`: circuit open for {} after {} failures in a row",
                                human(circuit.open_for),
                                circuit.failures
                            );
                        }
                    }
                }
            }
            Outcome::RetryAfter(wait) => budget.pause(&parts, wait).await,
            Outcome::Throttled => budget.pause(&parts, declared.default_pause).await,
        }
        budget.release(&parts, &lost).await;
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.renewal.stop();
        let Some(parts) = self.parts.take() else {
            return;
        };
        if !parts.holds() {
            return;
        }
        let name = parts.budget.name().to_string();
        tracing::debug!(
            target: "rwfw::budget",
            { budget.name = %name },
            "budget `{name}`: a permit was dropped without finish; charging the estimate and \
             freeing the slot"
        );
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let spent = self.spent;
        let lost = self.renewal.lost.clone();
        let clock = parts.budget.budgets.inner.clock.clone();
        let flight = InFlight::of(&parts.budget.budgets);
        handle.spawn(clock.scope(async move {
            let _flight = flight;
            let budget = parts.budget.clone();
            if let Some(reservation) = &parts.reservation {
                let amount = spent.map_or(reservation.estimate, |spent| {
                    i64::try_from(spent).unwrap_or(i64::MAX)
                });
                budget.settle(&parts.partition, reservation, amount).await;
            }
            budget.release(&parts, &lost).await;
        }));
    }
}

/// The renewal of a slot's lease, every third of it, from the acquire to the end of the permit;
/// a renewal that finds another holder stops and marks the lease lost. Dropped, it stops.
struct Renewal {
    handle: Option<tokio::task::JoinHandle<()>>,
    lost: Arc<AtomicBool>,
}

impl Renewal {
    fn start(parts: &Parts) -> Self {
        let lost = Arc::new(AtomicBool::new(false));
        let handle = parts.slot.and_then(|slot| {
            let handle = tokio::runtime::Handle::try_current().ok()?;
            let budget = parts.budget.clone();
            let partition = parts.partition.clone();
            let holder = parts.holder;
            let lease = budget.declared.lease;
            let every = (lease / 3).max(Duration::from_millis(100));
            let clock = budget.budgets.inner.clock.clone();
            let lost = lost.clone();
            Some(handle.spawn(clock.scope(async move {
                let lease_us = duration_micros(lease);
                loop {
                    tokio::time::sleep(every).await;
                    let renewed = quiet(database::renew_slot(
                        budget.store(),
                        budget.name(),
                        &partition,
                        slot,
                        holder,
                        lease_us,
                    ))
                    .await;
                    if let Some(Ok(false)) = renewed {
                        lost.store(true, Ordering::Release);
                        return;
                    }
                }
            })))
        });
        Self { handle, lost }
    }

    fn stop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

impl Drop for Renewal {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The permits of [`Budgets::acquire_all`]: what is done to them is done to each.
#[derive(Debug)]
pub struct Permits {
    permits: Vec<Permit>,
}

impl Permits {
    /// The same real cost for each.
    pub fn spent(mut self, cost: u64) -> Self {
        for permit in &mut self.permits {
            permit.spent = Some(cost);
        }
        self
    }

    pub async fn finish(self, outcome: Outcome) {
        let _ = tokio::spawn(async move {
            for permit in self.permits {
                permit.finish(outcome).await;
            }
        })
        .await;
    }

    pub async fn cancel(self) {
        let _ = tokio::spawn(async move {
            for permit in self.permits.into_iter().rev() {
                permit.cancel().await;
            }
        })
        .await;
    }

    /// Each permit, in the order of the budgets' names: when the answer of one does not hold
    /// for the other (a 429 of a per-tenant limit should not pause the global one).
    pub fn into_vec(self) -> Vec<Permit> {
        self.permits
    }
}

// ---------------------------------------------------------------------------------------------
// The outcome and the refusal
// ---------------------------------------------------------------------------------------------

/// What the provider answered, for [`Permit::finish`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Outcome {
    /// It answered: the failures in a row go back to zero.
    Ok,
    /// It failed (a 5xx, a timeout, a refused connection): one failure for the circuit.
    Failed,
    /// It asked to wait: the budget pauses for every instance, up to `max_pause`.
    RetryAfter(Duration),
    /// It throttled without saying for how long (a 429 without `Retry-After`): the budget
    /// pauses for its `default_pause`.
    Throttled,
}

impl Outcome {
    /// Decide by the answer: a 429 pauses (by `Retry-After`, or the `default_pause`); a 503 with
    /// `Retry-After` pauses and without it is a failure (a balancer with one bad backend); 500,
    /// 502 and 504 are failures; the rest is `Ok`.
    pub fn from_parts(status: StatusCode, headers: &HeaderMap) -> Self {
        match status.as_u16() {
            429 => retry_after(headers).map_or(Outcome::Throttled, Outcome::RetryAfter),
            503 => retry_after(headers).map_or(Outcome::Failed, Outcome::RetryAfter),
            500 | 502 | 504 => Outcome::Failed,
            _ => Outcome::Ok,
        }
    }
}

/// The `Retry-After` of an answer, in seconds or as an HTTP date (a date in the past is zero);
/// `None` without it or with anything else.
pub fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(secs) = value.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    let at = DateTime::<Utc>::from(httpdate::parse_http_date(value).ok()?);
    Some(
        (at - crate::clock::now())
            .to_std()
            .unwrap_or(Duration::ZERO),
    )
}

/// Why a budget refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Reason {
    /// The provider asked to wait (`Retry-After`).
    Paused,
    /// The circuit is open, or its probe is out.
    Circuit,
    Rate,
    Concurrency,
    /// The spend limit of the period.
    Spend,
    /// The database failed: the budget fails closed.
    Unavailable,
    /// A weight above the burst, or a cost above the cap: it never passes.
    Impossible,
}

impl Reason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Reason::Paused => "paused",
            Reason::Circuit => "circuit",
            Reason::Rate => "rate",
            Reason::Concurrency => "concurrency",
            Reason::Spend => "spend",
            Reason::Unavailable => "unavailable",
            Reason::Impossible => "impossible",
        }
    }

    /// Whether a `max_wait` waits for it in the request.
    fn waits(self) -> bool {
        matches!(
            self,
            Reason::Paused | Reason::Circuit | Reason::Rate | Reason::Concurrency
        )
    }
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A refusal of a budget. With `?` in a handler it is a 503 with `Retry-After` (a 500 when it
/// never passes); in a job, the job waits for it without spending an attempt.
#[derive(Debug, Clone)]
pub struct Refused {
    name: String,
    reason: Reason,
    retry_at: Option<DateTime<Utc>>,
    /// How far a job refused by the rate is spread after `retry_at`.
    spread: Duration,
}

impl Refused {
    /// The budget's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn reason(&self) -> Reason {
        self.reason
    }

    /// When an acquire may pass; `None` when the database failed or it never passes.
    pub fn retry_at(&self) -> Option<DateTime<Utc>> {
        self.retry_at
    }

    /// How long from `now` until `retry_at`.
    pub(crate) fn wait_from(&self, now: DateTime<Utc>) -> Option<Duration> {
        let at = self.retry_at?;
        Some((at - now).to_std().unwrap_or(Duration::ZERO))
    }

    /// When a job refused by this runs again: `retry_at`, spread when the rate refused.
    pub(crate) fn job_retry_at(&self) -> Option<DateTime<Utc>> {
        let at = self.retry_at?;
        let spread = self.spread.mul_f64(random_unit());
        Some(at + chrono::Duration::milliseconds(spread.as_millis() as i64))
    }
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = &self.name;
        match (self.reason, self.retry_at) {
            (Reason::Unavailable, _) => {
                write!(f, "budget `{name}`: the database is unavailable")
            }
            (Reason::Impossible, _) => write!(
                f,
                "budget `{name}`: this call never passes (its weight is above the burst, or its \
                 cost above the spend limit)"
            ),
            (reason, Some(at)) => write!(
                f,
                "budget `{name}` refused the call ({reason}) until {}",
                at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            ),
            (reason, None) => write!(f, "budget `{name}` refused the call ({reason})"),
        }
    }
}

impl std::error::Error for Refused {}

/// A budget's state in the database, for `app.budgets().show(..)`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct BudgetState {
    /// The pause, when one is on.
    pub paused_until: Option<DateTime<Utc>>,
    /// `retry_after` or `circuit`.
    pub pause_reason: Option<String>,
    /// Until when the circuit's probe is out.
    pub probe_until: Option<DateTime<Utc>>,
    /// The failures in a row.
    pub failures: i64,
    /// The concurrency slots held now.
    pub slots_taken: i64,
    /// What the current period of the spend limit spent and holds reserved.
    pub spent: i64,
    pub reserved: i64,
}

impl Budgets {
    /// The state of `name` in `partition` (`""` for none), read from the database.
    pub async fn show(&self, name: &str, partition: &str) -> Result<BudgetState, DbErr> {
        let budget = self.get(name);
        let partition = if partition.is_empty() {
            String::new()
        } else {
            crate::limits::stored_key(name, partition, false, None)
        };
        let store = self.store();
        let row = database::read(store, name, &partition).await?;
        let now = row.now;
        let mut state = BudgetState {
            paused_until: row
                .paused_until
                .filter(|until| *until > now)
                .map(from_micros),
            pause_reason: row
                .paused_until
                .filter(|until| *until > now)
                .and(row.pause_reason.clone()),
            probe_until: row
                .probe_until
                .filter(|until| *until > now)
                .map(from_micros),
            failures: row.failures,
            slots_taken: database::slots_taken(store, name, &partition).await?,
            ..BudgetState::default()
        };
        if let Some(spend) = &budget.declared.spend {
            let (period, _) = period_of(self.inner.clock.now(), spend);
            let (spent, reserved) = database::spend_of(store, name, &partition, &period).await?;
            state.spent = spent;
            state.reserved = reserved;
        }
        Ok(state)
    }

    /// Pause `name` for `pause`, as a `Retry-After` would (the tests' `app.budgets().pause`).
    #[cfg(feature = "testing")]
    pub(crate) async fn pause_for(&self, name: &str, pause: Duration) -> Result<(), DbErr> {
        database::pause(self.store(), name, "", duration_micros(pause)).await?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------------------------

/// The period of `now` in the spend limit's zone: its first day (`YYYY-MM-DD`) and the start of
/// the next one.
fn period_of(now: DateTime<Utc>, spend: &Spend) -> (String, Option<DateTime<Utc>>) {
    let Ok(timestamp) = jiff::Timestamp::from_microsecond(micros(now)) else {
        return (now.date_naive().to_string(), None);
    };
    let date = timestamp.to_zoned_datetime(spend.tz.clone()).date();
    let (first, next) = match spend.period {
        SpendPeriod::Day => (date, date.tomorrow()),
        SpendPeriod::Month => (date.first_of_month(), date.last_of_month().tomorrow()),
    };
    let next = next
        .ok()
        .and_then(|next| next.to_zoned_datetime(spend.tz.clone()).ok())
        .map(|start| from_micros(start.timestamp().as_microsecond()));
    (first.to_string(), next)
}

/// A cleanup within the deadline, without the breaker: a slot or a reservation to give back
/// should not wait for the breaker to close. `None` when it timed out.
async fn quiet<T>(operation: impl Future<Output = Result<T, DbErr>>) -> Option<Result<T, DbErr>> {
    let result = tokio::time::timeout(DEADLINE, operation).await.ok();
    if let Some(Err(error)) = &result {
        tracing::debug!(target: "rwfw::budget", "a budget's cleanup failed: {error}");
    }
    result
}

/// Run `operation` again once after a deadlock (40P01).
async fn retry_deadlock<T, F, Fut>(operation: F) -> Result<T, DbErr>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<T, DbErr>>,
{
    match operation().await {
        Err(error) if is_deadlock(&error) => operation().await,
        other => other,
    }
}

fn is_deadlock(error: &DbErr) -> bool {
    let text = error.to_string();
    text.contains("40P01") || text.contains("deadlock detected")
}

/// The deadline of a `max_wait`, 30 days at most (so `Duration::MAX` waits long, without
/// overflowing the instant).
fn deadline_of(wait: Duration) -> Instant {
    Instant::now() + wait.min(Duration::from_secs(30 * 24 * 3600))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers(retry_after: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(value) = retry_after {
            headers.insert(RETRY_AFTER, HeaderValue::from_str(value).unwrap());
        }
        headers
    }

    #[test]
    fn the_outcome_follows_the_status_and_retry_after() {
        let status = |code| StatusCode::from_u16(code).unwrap();
        assert_eq!(
            Outcome::from_parts(status(429), &headers(Some("30"))),
            Outcome::RetryAfter(Duration::from_secs(30))
        );
        assert_eq!(
            Outcome::from_parts(status(429), &headers(None)),
            Outcome::Throttled
        );
        assert_eq!(
            Outcome::from_parts(status(503), &headers(Some("5"))),
            Outcome::RetryAfter(Duration::from_secs(5))
        );
        assert_eq!(
            Outcome::from_parts(status(503), &headers(None)),
            Outcome::Failed
        );
        for code in [500, 502, 504] {
            assert_eq!(
                Outcome::from_parts(status(code), &headers(None)),
                Outcome::Failed
            );
        }
        for code in [200, 201, 400, 403, 404, 501] {
            assert_eq!(
                Outcome::from_parts(status(code), &headers(Some("9"))),
                Outcome::Ok
            );
        }
    }

    #[test]
    fn retry_after_reads_seconds_and_the_three_http_dates() {
        let clock = Clock::controlled();
        clock.freeze();
        clock.travel_to(
            DateTime::parse_from_rfc3339("1994-11-06T08:49:00Z")
                .unwrap()
                .with_timezone(&Utc),
        );
        clock.sync_scope(|| {
            assert_eq!(
                retry_after(&headers(Some(" 120 "))),
                Some(Duration::from_secs(120))
            );
            for date in [
                "Sun, 06 Nov 1994 08:49:37 GMT",
                "Sunday, 06-Nov-94 08:49:37 GMT",
                "Sun Nov  6 08:49:37 1994",
            ] {
                assert_eq!(
                    retry_after(&headers(Some(date))),
                    Some(Duration::from_secs(37)),
                    "{date}"
                );
            }
            assert_eq!(
                retry_after(&headers(Some("Sat, 05 Nov 1994 08:49:37 GMT"))),
                Some(Duration::ZERO)
            );
            assert_eq!(retry_after(&headers(Some("soon"))), None);
            assert_eq!(retry_after(&headers(Some("-5"))), None);
            assert_eq!(retry_after(&headers(None)), None);
        });
    }

    fn declaration(name: &str) -> BudgetDeclaration {
        BudgetDeclaration::new(name, "app")
    }

    fn checked(
        budget: BudgetDeclaration,
        over: BudgetOverride,
        timezone: Option<&str>,
    ) -> Result<Declared, String> {
        check_one(budget, over, timezone).map_err(|error| error.to_string())
    }

    #[test]
    fn the_boot_refuses_a_budget_without_controls_or_zone() {
        assert_eq!(
            checked(declaration("asaas"), BudgetOverride::default(), None).unwrap_err(),
            "budget `asaas`: declare at least one of rate, concurrency, circuit or spend"
        );
        let mut spend = declaration("asaas");
        spend.spend_per_day(100);
        assert_eq!(
            checked(spend.clone(), BudgetOverride::default(), None).unwrap_err(),
            "budget `asaas`: a spend limit needs a time zone: add .tz(..) or set \
             schedule.timezone (.tz(\"UTC\") for UTC)"
        );
        assert!(checked(spend.clone(), BudgetOverride::default(), Some("UTC")).is_ok());
        spend.tz("America/Nowhere");
        assert_eq!(
            checked(spend, BudgetOverride::default(), None).unwrap_err(),
            "budget `asaas`: unknown time zone `America/Nowhere`"
        );
        let mut rate = declaration("asaas");
        rate.rate(10, Duration::from_secs(60)).burst(11);
        assert!(
            checked(rate, BudgetOverride::default(), None)
                .unwrap_err()
                .starts_with("budget `asaas`: the rate must be")
        );
    }

    #[test]
    fn the_config_changes_the_numbers() {
        let mut budget = declaration("asaas");
        budget.rate(1000, Duration::from_secs(3600)).concurrency(4);
        let over = BudgetOverride {
            rate: Some(2000),
            concurrency: Some(2),
            spend_per_day: Some(80),
            tz: Some("America/Sao_Paulo".into()),
            ..BudgetOverride::default()
        };
        let declared = checked(budget, over, None).unwrap();
        let rate = declared.rate.unwrap();
        assert_eq!(
            (rate.limit, rate.period, rate.burst),
            (2000, Duration::from_secs(3600), 1)
        );
        assert_eq!(declared.concurrency, Some(2));
        let spend = declared.spend.unwrap();
        assert_eq!((spend.period, spend.cap), (SpendPeriod::Day, 80));
        assert_eq!(spend.tz_name, "America/Sao_Paulo");
    }

    #[test]
    fn the_period_is_the_day_or_month_of_the_zone() {
        let (tz, name) = crate::schedule::when::zone("America/Sao_Paulo").unwrap();
        let mut spend = Spend {
            period: SpendPeriod::Day,
            cap: 1,
            tz,
            tz_name: name,
        };
        // 02:30 UTC on the 15th is 23:30 on the 14th in São Paulo (UTC−3).
        let at = DateTime::parse_from_rfc3339("2026-12-15T02:30:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let (period, next) = period_of(at, &spend);
        assert_eq!(period, "2026-12-14");
        assert_eq!(next.unwrap().to_rfc3339(), "2026-12-15T03:00:00+00:00");
        spend.period = SpendPeriod::Month;
        let (period, next) = period_of(at, &spend);
        assert_eq!(period, "2026-12-01");
        assert_eq!(next.unwrap().to_rfc3339(), "2027-01-01T03:00:00+00:00");
    }

    /// Budgets on the system clock, on a database of their own.
    async fn on_the_system_clock(declare: impl FnOnce(&mut crate::limits::Limits)) -> Budgets {
        let config = crate::config::AppConfig::for_test("sqlite::memory:").unwrap();
        let db = crate::db::connect(&config).await.unwrap();
        crate::migration::run_pending_migrations(&db, &[])
            .await
            .unwrap();
        let mut limits = crate::limits::Limits::new();
        limits.module = "app".to_string();
        declare(&mut limits);
        let declared = check(
            std::mem::take(&mut limits.budgets),
            &LimitsConfig::default(),
            None,
        )
        .unwrap();
        Budgets::new(declared, &db, Clock::system())
    }

    #[tokio::test]
    async fn max_wait_sleeps_until_the_rate_lets_the_call_through() {
        let budgets = on_the_system_clock(|l| {
            l.budget("paced").rate(60, Duration::from_secs(60));
        })
        .await;
        let budget = budgets.get("paced");
        budget.acquire().await.unwrap().finish(Outcome::Ok).await;
        assert_eq!(budget.acquire().await.unwrap_err().reason(), Reason::Rate);
        let started = Instant::now();
        let permit = budget
            .acquire()
            .max_wait(Duration::from_secs(5))
            .await
            .unwrap();
        let waited = started.elapsed();
        assert!(waited >= Duration::from_millis(900), "{waited:?}");
        permit.finish(Outcome::Ok).await;
        // Past the wait, the refusal comes at once.
        let started = Instant::now();
        let refused = budget
            .acquire()
            .max_wait(Duration::from_millis(100))
            .await
            .unwrap_err();
        assert_eq!(refused.reason(), Reason::Rate);
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    #[tokio::test]
    async fn max_wait_waits_for_a_slot_and_not_for_a_long_pause() {
        let budgets = on_the_system_clock(|l| {
            l.budget("pool").concurrency(1);
        })
        .await;
        let budget = budgets.get("pool");
        let held = budget.acquire().await.unwrap();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            held.finish(Outcome::Ok).await;
        });
        let permit = budget
            .acquire()
            .max_wait(Duration::from_secs(10))
            .await
            .unwrap();
        permit
            .finish(Outcome::RetryAfter(Duration::from_secs(60)))
            .await;
        let started = Instant::now();
        let refused = budget
            .acquire()
            .max_wait(Duration::from_secs(2))
            .await
            .unwrap_err();
        assert_eq!(refused.reason(), Reason::Paused);
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    /// The slot's lease is renewed while a `max_wait` sleeps for the rate: no one else takes the
    /// slot of `concurrency(1)` meanwhile.
    #[tokio::test]
    async fn the_lease_holds_while_max_wait_sleeps_for_the_rate() {
        let budgets = on_the_system_clock(|l| {
            l.budget("slow")
                .rate(1, Duration::from_secs(3))
                .concurrency(1)
                .lease(Duration::from_secs(1));
        })
        .await;
        let budget = budgets.get("slow");
        budget.acquire().await.unwrap().finish(Outcome::Ok).await;
        let waiting = tokio::spawn({
            let budget = budget.clone();
            async move {
                budget
                    .acquire()
                    .max_wait(Duration::from_secs(5))
                    .await
                    .unwrap()
            }
        });
        // Past one lease and past two, the slot is still the waiting acquire's.
        for _ in 0..2 {
            tokio::time::sleep(Duration::from_millis(1100)).await;
            assert_eq!(budgets.show("slow", "").await.unwrap().slots_taken, 1);
        }
        waiting.await.unwrap().finish(Outcome::Ok).await;
    }

    #[tokio::test]
    async fn a_max_wait_of_duration_max_does_not_overflow() {
        let budgets = on_the_system_clock(|l| {
            l.budget("free").concurrency(1);
        })
        .await;
        let permit = budgets
            .get("free")
            .acquire()
            .max_wait(Duration::MAX)
            .await
            .unwrap();
        permit.finish(Outcome::Ok).await;
    }

    #[test]
    fn a_refusal_says_why_and_until_when() {
        let refused = Refused {
            name: "asaas".into(),
            reason: Reason::Rate,
            retry_at: Some(
                DateTime::parse_from_rfc3339("2026-12-14T10:00:05Z")
                    .unwrap()
                    .with_timezone(&Utc),
            ),
            spread: Duration::ZERO,
        };
        assert_eq!(
            refused.to_string(),
            "budget `asaas` refused the call (rate) until 2026-12-14T10:00:05Z"
        );
        assert_eq!(refused.job_retry_at(), refused.retry_at());
    }
}
