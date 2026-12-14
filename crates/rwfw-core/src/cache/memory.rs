//! The memory of the cache: the `memory` driver, `cache.local()`, and where `remember` keeps a
//! value while the database fails. A `quick_cache` bounded by weight: key + value + 96 bytes per
//! entry, so 100 thousand `null` values fit in what the cap promises.

use std::sync::Arc;

use quick_cache::sync::Cache as Quick;
use quick_cache::{DefaultHashBuilder, OptionsBuilder, Weighter};

/// The weight of an entry beyond its key and value: the `Arc`, the times, the map's slot.
const OVERHEAD: u64 = 96;

/// One entry: the JSON of the value (`None`: the tombstone of a `forget`) and its times, in
/// microseconds of the app's clock.
#[derive(Debug)]
pub(crate) struct Entry {
    pub(crate) value: Option<Vec<u8>>,
    pub(crate) written_at: i64,
    pub(crate) fresh_until: i64,
    pub(crate) expires_at: i64,
}

type Key = (String, String);

#[derive(Clone)]
struct ByWeight;

impl Weighter<Key, Arc<Entry>> for ByWeight {
    fn weight(&self, key: &Key, entry: &Arc<Entry>) -> u64 {
        (key.0.len() + key.1.len() + entry.value.as_ref().map_or(0, Vec::len)) as u64 + OVERHEAD
    }
}

pub(crate) struct MemoryCache {
    entries: Quick<Key, Arc<Entry>, ByWeight, DefaultHashBuilder>,
}

impl std::fmt::Debug for MemoryCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryCache")
            .field("weight", &self.entries.weight())
            .finish_non_exhaustive()
    }
}

impl MemoryCache {
    /// A cache of at most `capacity` bytes, whose shards each hold an entry of `largest` bytes:
    /// `quick_cache` refuses an entry heavier than its shard, so the shards are fewer when the
    /// cap is small.
    pub(crate) fn new(capacity: u64, largest: u64) -> Self {
        let capacity = capacity.max(1);
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        let mut shards = (cores * 4).next_power_of_two();
        while shards > 1 && capacity / (shards as u64) < largest.saturating_mul(2) {
            shards /= 2;
        }
        let options = OptionsBuilder::new()
            .shards(shards)
            .estimated_items_capacity((capacity / 1024).clamp(32, 1 << 20) as usize)
            .weight_capacity(capacity)
            .build()
            .expect("valid cache options");
        Self {
            entries: Quick::with_options(
                options,
                ByWeight,
                DefaultHashBuilder::default(),
                Default::default(),
            ),
        }
    }

    /// The entry of a key, unless it expired by `now` (it then leaves).
    pub(crate) fn get(&self, tenant: &str, key: &str, now: i64) -> Option<Arc<Entry>> {
        let id = (tenant.to_string(), key.to_string());
        let entry = self.entries.get(&id)?;
        if entry.expires_at <= now {
            self.entries.remove(&id);
            return None;
        }
        Some(entry)
    }

    pub(crate) fn put(&self, tenant: &str, key: &str, entry: Entry) {
        self.entries
            .insert((tenant.to_string(), key.to_string()), Arc::new(entry));
    }

    pub(crate) fn remove(&self, tenant: &str, key: &str) {
        self.entries.remove(&(tenant.to_string(), key.to_string()));
    }

    /// Remove the keys of `tenant` that start with `prefix`.
    pub(crate) fn remove_prefix(&self, tenant: &str, prefix: &str) {
        self.entries
            .retain(|(entry_tenant, key), _| !(entry_tenant == tenant && key.starts_with(prefix)));
    }

    #[cfg(feature = "testing")]
    pub(crate) fn clear(&self) {
        self.entries.clear();
    }

    /// The weight held now, for the tests.
    #[cfg(test)]
    pub(crate) fn weight(&self) -> u64 {
        self.entries.weight()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(value: &[u8], expires_at: i64) -> Entry {
        Entry {
            value: Some(value.to_vec()),
            written_at: 0,
            fresh_until: expires_at,
            expires_at,
        }
    }

    #[test]
    fn an_expired_entry_is_absent_and_leaves() {
        let cache = MemoryCache::new(1 << 20, 1024);
        cache.put("", "k", entry(b"1", 10));
        assert!(cache.get("", "k", 9).is_some());
        assert!(cache.get("", "k", 10).is_none());
        assert_eq!(cache.weight(), 0);
    }

    #[test]
    fn tenants_never_share_a_key_and_prefixes_stay_in_their_tenant() {
        let cache = MemoryCache::new(1 << 20, 1024);
        cache.put("a", "user:1", entry(b"a", 10));
        cache.put("b", "user:1", entry(b"b", 10));
        cache.put("a", "post:1", entry(b"p", 10));
        assert_eq!(
            cache.get("b", "user:1", 0).unwrap().value.as_deref(),
            Some(&b"b"[..])
        );
        cache.remove_prefix("a", "user:");
        assert!(cache.get("a", "user:1", 0).is_none());
        assert!(cache.get("b", "user:1", 0).is_some());
        assert!(cache.get("a", "post:1", 0).is_some());
    }

    #[test]
    fn a_large_value_fits_a_small_cap() {
        // 2 MB of cap and a value of 1 MB: the shards shrink so one holds it.
        let cache = MemoryCache::new(2 << 20, 1 << 20);
        cache.put("", "big", entry(&vec![b'x'; 1 << 20], 10));
        assert!(cache.get("", "big", 0).is_some());
    }

    #[test]
    fn the_weight_counts_the_overhead() {
        let cache = MemoryCache::new(1 << 20, 1024);
        cache.put("", "k", entry(b"null", 10));
        assert_eq!(cache.weight(), 1 + 4 + OVERHEAD);
    }
}
