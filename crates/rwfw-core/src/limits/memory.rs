//! The `memory` driver of the rate limits, which is also where a limit with `Fail::Open` counts
//! while the database fails, and the refusals this instance remembers.
//!
//! Each limit has its own map, of at most `limits.memory_keys` keys. When it is full, only keys
//! with `tat ≤ now` leave, which are the same as absent ones: an active key is never evicted,
//! because in a security limit evicting is failing open, and one name never evicts another's.

use std::collections::HashMap;
use std::sync::Mutex;

use super::gcra::{self, Decision, Params};

/// The most often a full map is swept, in microseconds of the app's clock.
const SWEEP_EVERY: i64 = 1_000_000;

/// What a hit on the memory driver did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MemoryHit {
    Decided(Decision),
    /// The map is full of active keys and this key is new.
    Full,
}

#[derive(Debug)]
pub(crate) struct MemoryStore {
    capacity: usize,
    limits: Mutex<HashMap<String, Keys>>,
}

#[derive(Debug, Default)]
struct Keys {
    tats: HashMap<String, i64>,
    swept_at: Option<i64>,
}

impl Keys {
    /// Make room for one key: drop the expired ones, at most once a second.
    fn room(&mut self, now: i64, capacity: usize) -> bool {
        if self.tats.len() < capacity {
            return true;
        }
        if self.swept_at.is_some_and(|at| now < at + SWEEP_EVERY) {
            return false;
        }
        self.swept_at = Some(now);
        self.tats.retain(|_, tat| *tat > now);
        self.tats.len() < capacity
    }
}

impl MemoryStore {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            limits: Mutex::new(HashMap::new()),
        }
    }

    fn with<T>(&self, name: &str, f: impl FnOnce(&mut Keys) -> T) -> T {
        let mut limits = self.limits.lock().unwrap_or_else(|e| e.into_inner());
        let keys = match limits.get_mut(name) {
            Some(keys) => keys,
            None => limits.entry(name.to_string()).or_default(),
        };
        f(keys)
    }

    pub(crate) fn hit(&self, name: &str, key: &str, now: i64, n: u32, params: Params) -> MemoryHit {
        let capacity = self.capacity;
        self.with(name, |keys| {
            let tat = keys.tats.get(key).copied();
            let decision = gcra::hit(tat, now, n, params);
            if let Decision::Allowed { tat: next } = decision {
                if tat.is_none() && !keys.room(now, capacity) {
                    return MemoryHit::Full;
                }
                keys.tats.insert(key.to_string(), next);
            }
            MemoryHit::Decided(decision)
        })
    }

    /// The decision of a hit now, without taking it.
    pub(crate) fn check(
        &self,
        name: &str,
        key: &str,
        now: i64,
        n: u32,
        params: Params,
    ) -> Decision {
        self.with(name, |keys| {
            gcra::hit(keys.tats.get(key).copied(), now, n, params)
        })
    }

    pub(crate) fn undo(&self, name: &str, key: &str, taken: i64, now: i64, n: u32, params: Params) {
        self.with(name, |keys| {
            if let Some(tat) = keys.tats.get_mut(key) {
                *tat -= gcra::give_back(taken, now, n, params);
                if *tat <= now {
                    keys.tats.remove(key);
                }
            }
        });
    }

    pub(crate) fn reset(&self, name: &str, key: &str) {
        self.with(name, |keys| {
            keys.tats.remove(key);
        });
    }

    /// Forget every key of every limit.
    pub(crate) fn clear(&self) {
        self.limits
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Whether a key would be refused now, for the test helpers.
    #[cfg(feature = "testing")]
    pub(crate) fn tat(&self, name: &str, key: &str) -> Option<i64> {
        self.with(name, |keys| keys.tats.get(key).copied())
    }
}

/// The refusals of the database this instance remembers: `(name, key) → until`, for at most
/// `min(retry_after, 5 s)`. Until then a key is refused without a write: a flood on a barred
/// key costs at most one write every 5 s per instance.
#[derive(Debug, Default)]
pub(crate) struct Refusals {
    /// Per key: until when the refusal is remembered, and when a hit passes (the wait the
    /// refusal reports, which may be longer).
    until: Mutex<HashMap<(String, String), (i64, i64)>>,
}

/// The longest a refusal is remembered, in microseconds.
pub(crate) const REMEMBER_REFUSAL: i64 = 5_000_000;
const REFUSALS: usize = 10_000;

impl Refusals {
    /// The wait left of a remembered refusal.
    pub(crate) fn get(&self, name: &str, key: &str, now: i64) -> Option<i64> {
        let mut until = self.until.lock().unwrap_or_else(|e| e.into_inner());
        let entry = (name.to_string(), key.to_string());
        match until.get(&entry) {
            Some((remembered, passes)) if *remembered > now => Some(*passes - now),
            Some(_) => {
                until.remove(&entry);
                None
            }
            None => None,
        }
    }

    pub(crate) fn remember(&self, name: &str, key: &str, now: i64, retry_after: i64) {
        let mut until = self.until.lock().unwrap_or_else(|e| e.into_inner());
        if until.len() >= REFUSALS {
            until.retain(|_, (remembered, _)| *remembered > now);
            if until.len() >= REFUSALS {
                return;
            }
        }
        until.insert(
            (name.to_string(), key.to_string()),
            (now + retry_after.min(REMEMBER_REFUSAL), now + retry_after),
        );
    }

    pub(crate) fn forget(&self, name: &str, key: &str) {
        self.until
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(name.to_string(), key.to_string()));
    }

    pub(crate) fn clear(&self) {
        self.until.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: i64 = 1_000_000;

    #[test]
    fn a_full_map_drops_only_expired_keys() {
        let store = MemoryStore::new(2);
        let params = Params::new(1, 60 * SECOND, 1);
        assert!(matches!(
            store.hit("x", "a", 0, 1, params),
            MemoryHit::Decided(Decision::Allowed { .. })
        ));
        assert!(matches!(
            store.hit("x", "b", 0, 1, params),
            MemoryHit::Decided(Decision::Allowed { .. })
        ));
        assert_eq!(store.hit("x", "c", 0, 1, params), MemoryHit::Full);
        // Another limit has its own map.
        assert!(matches!(
            store.hit("y", "c", 0, 1, params),
            MemoryHit::Decided(Decision::Allowed { .. })
        ));
        // A refused hit on a full map still refuses, without needing room.
        assert!(matches!(
            store.hit("x", "a", 0, 1, params),
            MemoryHit::Decided(Decision::Refused { .. })
        ));
        // Once a and b are past, c gets in.
        assert!(matches!(
            store.hit("x", "c", 61 * SECOND, 1, params),
            MemoryHit::Decided(Decision::Allowed { .. })
        ));
    }

    #[test]
    fn a_refusal_is_remembered_for_at_most_five_seconds() {
        let refusals = Refusals::default();
        refusals.remember("x", "k", 0, 60 * SECOND);
        // It reports the whole wait, not the 5 s it is remembered for.
        assert_eq!(refusals.get("x", "k", SECOND), Some(59 * SECOND));
        assert_eq!(refusals.get("x", "k", 5 * SECOND), None);
        refusals.remember("x", "k", 0, SECOND);
        refusals.forget("x", "k");
        assert_eq!(refusals.get("x", "k", 0), None);
    }
}
