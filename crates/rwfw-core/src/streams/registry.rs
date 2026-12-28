//! The streams open on this instance: their slots, the notices that make them check again, the
//! caches of the rules and of the session's user, and the counters of `/health`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

use tokio::sync::{Notify, Semaphore};
use uuid::Uuid;

use super::{RECHECK, SESSIONS_REVOKED, SIGNED_OUT};
use crate::auth::CurrentUser;
use crate::bus::{Bus, Delivery};

/// How long a rule's answer at the opening holds, per session and channel.
const RULE_CACHE: Duration = Duration::from_secs(30);
/// The opens of a user or an address: a burst of 20, then one a second (60 a minute).
const OPEN_BURST: f64 = 20.0;
const OPENS_PER_SECOND: f64 = 1.0;
/// The aggregated warnings go out once a minute.
const WARN_EVERY: Duration = Duration::from_secs(60);
/// How long a notice may wait, so the notices of one user make one check.
pub(crate) const NOTICE_WAIT: Duration = Duration::from_secs(2);
/// A gap of the notices spreads the checks of every stream over this.
pub(crate) const GAP_SPREAD: Duration = Duration::from_secs(30);
/// The calls of one key: a burst of this many, then `streams.socket_calls_per_minute`.
pub(crate) const CALL_BURST: f64 = 20.0;

/// Whose slot a stream takes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Bucket {
    User(Uuid),
    /// The key of the client's address (`ClientIp::key`).
    Ip(String),
    /// A client whose address is unknown: one shared bucket.
    Unknown,
    /// The sockets of a key (`streams::Socket`): they never take a page's slot.
    Key(String),
}

impl Bucket {
    fn rate_key(&self) -> String {
        match self {
            Bucket::User(id) => format!("u:{id}"),
            Bucket::Ip(key) => format!("ip:{key}"),
            Bucket::Unknown => "?".to_string(),
            Bucket::Key(key) => format!("k:{key}"),
        }
    }
}

/// What the registry tells a stream: check again, or leave for a newer one.
#[derive(Debug)]
pub(crate) struct Signal {
    notify: Notify,
    evicted: AtomicBool,
    /// The longest wait before checking again, in ms; `u64::MAX` when none is asked.
    recheck_within: AtomicU64,
}

impl Signal {
    fn new() -> Self {
        Self {
            notify: Notify::new(),
            evicted: AtomicBool::new(false),
            recheck_within: AtomicU64::new(u64::MAX),
        }
    }

    fn recheck(&self, within: Duration) {
        self.recheck_within
            .fetch_min(within.as_millis() as u64, Ordering::Relaxed);
        self.notify.notify_one();
    }

    fn evict(&self) {
        self.evicted.store(true, Ordering::Relaxed);
        self.notify.notify_one();
    }

    pub(crate) async fn notified(&self) {
        self.notify.notified().await;
    }

    pub(crate) fn is_evicted(&self) -> bool {
        self.evicted.load(Ordering::Relaxed)
    }

    /// The check asked since the last call, and how long it may wait.
    pub(crate) fn take_recheck(&self) -> Option<Duration> {
        match self.recheck_within.swap(u64::MAX, Ordering::Relaxed) {
            u64::MAX => None,
            ms => Some(Duration::from_millis(ms)),
        }
    }
}

/// A stream's place in the registry: it leaves when this goes.
pub(crate) struct Slot {
    id: u64,
    registry: Arc<Registry>,
    pub(crate) signal: Arc<Signal>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.registry.remove(self.id);
    }
}

struct Conn {
    bucket: Bucket,
    user: Option<Uuid>,
    /// The hash of the session's cookie, never the cookie.
    session: Option<String>,
    key: Option<String>,
    signal: Arc<Signal>,
}

#[derive(Default)]
struct Conns {
    next_id: u64,
    by_id: HashMap<u64, Conn>,
    /// Each bucket's streams, oldest first.
    buckets: HashMap<Bucket, VecDeque<u64>>,
}

/// Events in the last minute, in one-second slots.
struct Window {
    slots: Mutex<[(u64, u64); 60]>,
}

impl Window {
    fn new() -> Self {
        Self {
            slots: Mutex::new([(u64::MAX, 0); 60]),
        }
    }

    fn second() -> u64 {
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_secs()
    }

    fn hit(&self) {
        let now = Self::second();
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let slot = &mut slots[(now % 60) as usize];
        if slot.0 != now {
            *slot = (now, 0);
        }
        slot.1 += 1;
    }

    fn last_minute(&self) -> u64 {
        let now = Self::second();
        let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        slots
            .iter()
            .filter(|(second, _)| *second != u64::MAX && now.saturating_sub(*second) < 60)
            .map(|(_, count)| count)
            .sum()
    }
}

/// Counts that go to the log once a minute.
struct Aggregate {
    counts: HashMap<String, u64>,
    since: Instant,
}

/// The ceilings of the slots.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Ceilings {
    pub(crate) per_user: usize,
    pub(crate) per_ip: usize,
    /// The sockets of one key.
    pub(crate) per_key: usize,
    pub(crate) total: Total,
}

/// The instance's ceiling: a number, or `auto` read at the first slot.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Total {
    Fixed(usize),
    Auto,
}

pub(crate) struct Registry {
    ceilings: Ceilings,
    /// `Total::Auto`, once read.
    auto_total: OnceLock<usize>,
    conns: Mutex<Conns>,
    opens: Window,
    refreshes: Window,
    rates: Mutex<HashMap<String, (f64, Instant)>>,
    rules: Mutex<HashMap<(String, String), (Instant, bool)>>,
    users: Mutex<HashMap<String, (Instant, Option<CurrentUser>)>>,
    user_ttl: Duration,
    /// Whether the app has accounts (`auth_users`), asked once.
    accounts: tokio::sync::OnceCell<bool>,
    notices: AtomicBool,
    refusals: Mutex<Aggregate>,
    warned_unknown: AtomicBool,
    /// The sockets of this instance, and the calls that outlived theirs.
    sockets: AtomicUsize,
    sockets_gone: Notify,
    /// The calls of each key: tokens and when they were counted.
    calls: Mutex<HashMap<String, (f64, Instant)>>,
    /// `streams.socket_calls_in_flight`.
    pub(crate) in_flight: Arc<Semaphore>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Registry {
    pub(crate) fn new(ceilings: Ceilings, recheck: Duration, in_flight: usize) -> Arc<Self> {
        Arc::new(Self {
            ceilings,
            auto_total: OnceLock::new(),
            conns: Mutex::default(),
            opens: Window::new(),
            refreshes: Window::new(),
            rates: Mutex::default(),
            rules: Mutex::default(),
            users: Mutex::default(),
            user_ttl: (recheck / 2).min(RULE_CACHE),
            accounts: tokio::sync::OnceCell::new(),
            notices: AtomicBool::new(false),
            refusals: Mutex::new(Aggregate {
                counts: HashMap::new(),
                since: Instant::now(),
            }),
            warned_unknown: AtomicBool::new(false),
            sockets: AtomicUsize::new(0),
            sockets_gone: Notify::new(),
            calls: Mutex::default(),
            in_flight: Arc::new(Semaphore::new(in_flight.max(1))),
        })
    }

    /// Take a slot in `bucket`. A full bucket gives its oldest stream's slot to the new one
    /// (that stream stops with `full`); a full instance gives `None`.
    pub(crate) fn reserve(
        self: &Arc<Self>,
        bucket: Bucket,
        user: Option<Uuid>,
        session: Option<String>,
        key: Option<String>,
    ) -> Option<Slot> {
        let limit = match &bucket {
            Bucket::User(_) => self.ceilings.per_user,
            Bucket::Ip(_) => self.ceilings.per_ip,
            Bucket::Key(_) => self.ceilings.per_key,
            Bucket::Unknown => {
                if !self.warned_unknown.swap(true, Ordering::Relaxed) {
                    tracing::warn!(
                        target: "rwfw::streams",
                        "a live page came from a client whose address is unknown (a trusted \
                         proxy that sent no X-Forwarded-For?); such clients share {} slots",
                        self.ceilings.per_ip.saturating_mul(30)
                    );
                }
                self.ceilings.per_ip.saturating_mul(30)
            }
        }
        .max(1);
        let total = self.total();
        let mut conns = lock(&self.conns);
        let Conns {
            next_id,
            by_id,
            buckets,
        } = &mut *conns;
        let ids = buckets.entry(bucket.clone()).or_default();
        while ids.len() >= limit {
            let Some(oldest) = ids.pop_front() else {
                break;
            };
            if let Some(conn) = by_id.remove(&oldest) {
                conn.signal.evict();
            }
        }
        if by_id.len() >= total {
            if ids.is_empty() {
                buckets.remove(&bucket);
            }
            return None;
        }
        let id = *next_id;
        *next_id += 1;
        ids.push_back(id);
        let signal = Arc::new(Signal::new());
        by_id.insert(
            id,
            Conn {
                bucket,
                user,
                session,
                key,
                signal: signal.clone(),
            },
        );
        Some(Slot {
            id,
            registry: self.clone(),
            signal,
        })
    }

    /// The instance's ceiling.
    fn total(&self) -> usize {
        match self.ceilings.total {
            Total::Fixed(total) => total.max(1),
            Total::Auto => *self.auto_total.get_or_init(super::auto_total),
        }
    }

    fn remove(&self, id: u64) {
        let mut conns = lock(&self.conns);
        let Some(conn) = conns.by_id.remove(&id) else {
            return;
        };
        if let Some(ids) = conns.buckets.get_mut(&conn.bucket) {
            ids.retain(|other| *other != id);
            if ids.is_empty() {
                conns.buckets.remove(&conn.bucket);
            }
        }
    }

    /// The streams open on this instance.
    pub(crate) fn open(&self) -> usize {
        lock(&self.conns).by_id.len()
    }

    /// A socket, or a call that outlived its socket, counted until the guard goes.
    pub(crate) fn socket(self: &Arc<Self>) -> SocketGuard {
        self.sockets.fetch_add(1, Ordering::AcqRel);
        SocketGuard {
            registry: self.clone(),
        }
    }

    /// The sockets of this instance and the calls that outlived them.
    pub(crate) fn sockets(&self) -> usize {
        self.sockets.load(Ordering::Acquire)
    }

    /// Wait until no socket is left, up to `deadline`; whether none is.
    pub(crate) async fn sockets_drained(&self, deadline: Duration) -> bool {
        let wait = async {
            loop {
                let gone = self.sockets_gone.notified();
                tokio::pin!(gone);
                gone.as_mut().enable();
                if self.sockets() == 0 {
                    return;
                }
                gone.await;
            }
        };
        tokio::time::timeout(deadline, wait).await.is_ok()
    }

    /// Whether `key` may make one more call now; else how long until it may.
    pub(crate) fn allow_call(&self, key: &str, per_minute: u32) -> Result<(), Duration> {
        let per_second = f64::from(per_minute.max(1)) / 60.0;
        let now = Instant::now();
        let mut calls = lock(&self.calls);
        if calls.len() > 10_000 {
            calls.retain(|_, (tokens, at)| {
                *tokens + now.duration_since(*at).as_secs_f64() * per_second < CALL_BURST
            });
        }
        let (tokens, at) = calls.entry(key.to_string()).or_insert((CALL_BURST, now));
        *tokens = (*tokens + now.duration_since(*at).as_secs_f64() * per_second).min(CALL_BURST);
        *at = now;
        if *tokens >= 1.0 {
            *tokens -= 1.0;
            Ok(())
        } else {
            Err(Duration::from_secs_f64((1.0 - *tokens) / per_second))
        }
    }

    /// Whether `bucket` may open one more stream now.
    pub(crate) fn allow_open(&self, bucket: &Bucket) -> bool {
        let now = Instant::now();
        let mut rates = lock(&self.rates);
        if rates.len() > 10_000 {
            rates.retain(|_, (tokens, at)| {
                *tokens + now.duration_since(*at).as_secs_f64() * OPENS_PER_SECOND < OPEN_BURST
            });
        }
        let (tokens, at) = rates.entry(bucket.rate_key()).or_insert((OPEN_BURST, now));
        *tokens =
            (*tokens + now.duration_since(*at).as_secs_f64() * OPENS_PER_SECOND).min(OPEN_BURST);
        *at = now;
        if *tokens >= 1.0 {
            *tokens -= 1.0;
            true
        } else {
            false
        }
    }

    pub(crate) fn opened(&self) {
        self.opens.hit();
    }

    /// The streams opened in the last minute.
    pub(crate) fn opens_last_minute(&self) -> u64 {
        self.opens.last_minute()
    }

    pub(crate) fn refreshed(&self) {
        self.refreshes.hit();
    }

    /// The refreshes a second over the last minute.
    pub(crate) fn refreshes_per_second(&self) -> f64 {
        self.refreshes.last_minute() as f64 / 60.0
    }

    /// A custom rule's answer at the opening, under 30 s old.
    pub(crate) fn cached_rule(&self, session: &str, channel: &str) -> Option<bool> {
        let rules = lock(&self.rules);
        rules
            .get(&(session.to_string(), channel.to_string()))
            .filter(|(at, _)| at.elapsed() < RULE_CACHE)
            .map(|(_, allowed)| *allowed)
    }

    pub(crate) fn cache_rule(&self, session: &str, channel: &str, allowed: bool) {
        let mut rules = lock(&self.rules);
        if rules.len() > 50_000 {
            rules.retain(|_, (at, _)| at.elapsed() < RULE_CACHE);
        }
        rules.insert(
            (session.to_string(), channel.to_string()),
            (Instant::now(), allowed),
        );
    }

    /// The user of a session, as loaded a moment ago for another stream of it.
    pub(crate) fn remembered_user(&self, session: &str) -> Option<Option<CurrentUser>> {
        let users = lock(&self.users);
        users
            .get(session)
            .filter(|(at, _)| at.elapsed() < self.user_ttl)
            .map(|(_, user)| user.clone())
    }

    /// Whether the account `user` is blocked. The id a route gives a stream with `.user(..)` may be
    /// of an app without mod-auth: nobody is blocked there.
    pub(crate) async fn blocked(
        &self,
        db: &sea_orm::DatabaseConnection,
        user: Uuid,
    ) -> Result<bool, sea_orm::DbErr> {
        let accounts = self
            .accounts
            .get_or_try_init(|| crate::auth::has_table(db, "auth_users"))
            .await?;
        Ok(*accounts && crate::auth::is_blocked(db, user).await?)
    }

    pub(crate) fn remember_user(&self, session: &str, user: Option<CurrentUser>) {
        let mut users = lock(&self.users);
        if users.len() > 10_000 {
            users.retain(|_, (at, _)| at.elapsed() < self.user_ttl);
        }
        users.insert(session.to_string(), (Instant::now(), user));
    }

    /// Forget what was cached for `sessions`.
    fn forget(&self, sessions: &HashSet<String>) {
        lock(&self.rules).retain(|(session, _), _| !sessions.contains(session));
        lock(&self.users).retain(|session, _| !sessions.contains(session));
    }

    /// Make the streams that match check again within `within`.
    fn recheck_where(&self, within: Duration, matches: impl Fn(&Conn) -> bool) -> usize {
        let conns = lock(&self.conns);
        let mut sessions = HashSet::new();
        let mut count = 0;
        for conn in conns.by_id.values().filter(|conn| matches(conn)) {
            if let Some(session) = &conn.session {
                sessions.insert(session.clone());
            }
            conn.signal.recheck(within);
            count += 1;
        }
        drop(conns);
        self.forget(&sessions);
        count
    }

    /// The streams of `user` check again: the session and the rules.
    pub(crate) fn recheck_user(&self, user: Uuid) {
        self.recheck_where(NOTICE_WAIT, |conn| conn.user == Some(user));
    }

    /// The data streams of `key` check again.
    pub(crate) fn recheck_key(&self, key: &str) {
        self.recheck_where(NOTICE_WAIT, |conn| conn.key.as_deref() == Some(key));
    }

    /// Every stream checks again, spread over `within`.
    pub(crate) fn recheck_all(&self, within: Duration) {
        lock(&self.rules).clear();
        lock(&self.users).clear();
        self.recheck_where(within, |_| true);
    }

    /// A notice the instance heard.
    fn notice(&self, channel: &str, id: &str) {
        match (channel, id) {
            (RECHECK, "*") => {
                // A role lost a permission: every stream, spread so the database is not hit
                // at once.
                let open = self.open() as u64;
                let within = Duration::from_millis(open.clamp(2_000, 30_000));
                self.recheck_all(within);
            }
            (RECHECK, id) if id.starts_with("key:") => self.recheck_key(&id[4..]),
            (RECHECK | SIGNED_OUT | SESSIONS_REVOKED, id) => match id.parse::<Uuid>() {
                Ok(user) => self.recheck_user(user),
                Err(_) => tracing::debug!(
                    target: "rwfw::streams",
                    channel, "a notice without a user's id, ignored"
                ),
            },
            _ => {}
        }
    }

    /// Start the task that hears the notices, once: with the first stream.
    pub(crate) fn hear_notices(self: &Arc<Self>, bus: &Bus) {
        if self.notices.swap(true, Ordering::AcqRel) {
            return;
        }
        let registry = Arc::downgrade(self);
        let bus = bus.clone();
        tokio::spawn(async move {
            let subscription = bus.subscribe([SESSIONS_REVOKED, SIGNED_OUT, RECHECK]).await;
            let mut subscription = match subscription {
                Ok(subscription) => subscription,
                Err(error) => {
                    tracing::warn!(
                        target: "rwfw::streams",
                        error = %error,
                        "the live pages cannot hear the notices of sign-out and access"
                    );
                    if let Some(registry) = registry.upgrade() {
                        registry.notices.store(false, Ordering::Release);
                    }
                    return;
                }
            };
            while let Some(delivery) = subscription.recv().await {
                let Some(registry) = Weak::upgrade(&registry) else {
                    return;
                };
                match delivery {
                    Delivery::Message(message) => registry.notice(message.channel(), message.id()),
                    Delivery::Gap(_) => registry.recheck_all(GAP_SPREAD),
                }
            }
        });
    }

    /// A refused stream, for the warning of once a minute.
    pub(crate) fn refused(&self, what: String) {
        let mut refusals = lock(&self.refusals);
        *refusals.counts.entry(what).or_default() += 1;
        if refusals.since.elapsed() >= WARN_EVERY {
            let mut counts: Vec<(String, u64)> = refusals.counts.drain().collect();
            counts.sort();
            for (what, count) in counts {
                tracing::warn!(target: "rwfw::streams", count, "live pages refused: {what}");
            }
            refusals.since = Instant::now();
        }
    }
}

/// A socket of the instance ([`Registry::socket`]).
pub(crate) struct SocketGuard {
    registry: Arc<Registry>,
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        if self.registry.sockets.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.registry.sockets_gone.notify_waiters();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry(per_user: usize, total: usize) -> Arc<Registry> {
        Registry::new(
            Ceilings {
                per_user,
                per_ip: 2,
                per_key: 2,
                total: Total::Fixed(total),
            },
            Duration::from_secs(300),
            32,
        )
    }

    #[test]
    fn a_full_bucket_gives_the_oldest_slot_away() {
        let registry = registry(2, 10);
        let user = Uuid::now_v7();
        let first = registry
            .reserve(Bucket::User(user), Some(user), None, None)
            .unwrap();
        let second = registry
            .reserve(Bucket::User(user), Some(user), None, None)
            .unwrap();
        let third = registry
            .reserve(Bucket::User(user), Some(user), None, None)
            .unwrap();
        assert!(first.signal.is_evicted());
        assert!(!second.signal.is_evicted() && !third.signal.is_evicted());
        assert_eq!(registry.open(), 2);
        drop(first);
        assert_eq!(registry.open(), 2);
        drop(second);
        assert_eq!(registry.open(), 1);
    }

    #[test]
    fn a_full_instance_refuses() {
        let registry = registry(5, 2);
        let a = registry.reserve(Bucket::Ip("1.1.1.1".into()), None, None, None);
        let b = registry.reserve(Bucket::Ip("2.2.2.2".into()), None, None, None);
        assert!(a.is_some() && b.is_some());
        assert!(
            registry
                .reserve(Bucket::Ip("3.3.3.3".into()), None, None, None)
                .is_none()
        );
        drop(a);
        assert!(
            registry
                .reserve(Bucket::Ip("3.3.3.3".into()), None, None, None)
                .is_some()
        );
    }

    #[test]
    fn the_opens_have_a_rate() {
        let registry = registry(5, 5);
        let bucket = Bucket::Ip("9.9.9.9".into());
        for _ in 0..20 {
            assert!(registry.allow_open(&bucket));
        }
        assert!(!registry.allow_open(&bucket));
        assert!(registry.allow_open(&Bucket::Ip("8.8.8.8".into())));
    }

    #[test]
    fn a_key_evicts_only_its_own_sockets() {
        let registry = registry(5, 10);
        let user = Uuid::now_v7();
        let page = registry
            .reserve(Bucket::User(user), Some(user), None, None)
            .unwrap();
        let key = |name: &str| Bucket::Key(name.to_string());
        let first = registry
            .reserve(key("device:7"), Some(user), None, Some("device:7".into()))
            .unwrap();
        let other = registry
            .reserve(key("device:9"), Some(user), None, Some("device:9".into()))
            .unwrap();
        let second = registry
            .reserve(key("device:7"), Some(user), None, Some("device:7".into()))
            .unwrap();
        assert!(!first.signal.is_evicted());
        let third = registry
            .reserve(key("device:7"), Some(user), None, Some("device:7".into()))
            .unwrap();
        assert!(first.signal.is_evicted());
        for kept in [&page, &other, &second, &third] {
            assert!(!kept.signal.is_evicted());
        }
    }

    #[test]
    fn a_key_has_a_rate_of_calls() {
        let registry = registry(5, 10);
        for _ in 0..20 {
            assert!(registry.allow_call("device:7", 60).is_ok());
        }
        let wait = registry.allow_call("device:7", 60).unwrap_err();
        assert!(
            wait <= Duration::from_secs(1) && wait > Duration::ZERO,
            "{wait:?}"
        );
        assert!(registry.allow_call("device:9", 60).is_ok());
    }

    #[tokio::test]
    async fn the_sockets_are_counted_until_they_go() {
        let registry = registry(5, 10);
        assert!(registry.sockets_drained(Duration::ZERO).await);
        let a = registry.socket();
        let b = registry.socket();
        assert_eq!(registry.sockets(), 2);
        assert!(!registry.sockets_drained(Duration::from_millis(10)).await);
        drop(a);
        let waiting = {
            let registry = registry.clone();
            tokio::spawn(async move { registry.sockets_drained(Duration::from_secs(5)).await })
        };
        tokio::task::yield_now().await;
        drop(b);
        assert!(waiting.await.unwrap());
    }

    #[test]
    fn a_notice_rechecks_the_users_streams_and_forgets_their_caches() {
        let registry = registry(5, 10);
        let alice = Uuid::now_v7();
        let bob = Uuid::now_v7();
        let a = registry
            .reserve(Bucket::User(alice), Some(alice), Some("sa".into()), None)
            .unwrap();
        let b = registry
            .reserve(Bucket::User(bob), Some(bob), Some("sb".into()), None)
            .unwrap();
        registry.cache_rule("sa", "shop.orders.1", true);
        registry.cache_rule("sb", "shop.orders.2", true);
        registry.notice(SIGNED_OUT, &alice.to_string());
        assert_eq!(a.signal.take_recheck(), Some(NOTICE_WAIT));
        assert_eq!(a.signal.take_recheck(), None);
        assert_eq!(b.signal.take_recheck(), None);
        assert_eq!(registry.cached_rule("sa", "shop.orders.1"), None);
        assert_eq!(registry.cached_rule("sb", "shop.orders.2"), Some(true));
        registry.notice(RECHECK, "not-a-user");
        assert_eq!(b.signal.take_recheck(), None);
        registry.notice(RECHECK, "*");
        assert!(a.signal.take_recheck().is_some() && b.signal.take_recheck().is_some());
    }
}
