#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

#[derive(Clone, Debug)]
pub struct CacheConfig {
    pub max_entries: usize,
    pub default_ttl: Option<Duration>,
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            max_entries: 4096,
            default_ttl: None,
        }
    }
}

struct CacheEntry<V> {
    value: V,
    expires_at: Option<Instant>,
    seq: u64,
}

impl<V> CacheEntry<V> {
    fn is_expired(&self, now: Instant) -> bool {
        self.expires_at.is_some_and(|t| now >= t)
    }
}

struct CacheInner<K, V> {
    map: HashMap<K, CacheEntry<V>>,
    order: VecDeque<(K, u64)>,
    next_seq: u64,
}

/// Universal, thread-safe, bounded per-module cache with optional TTL,
/// atomic in-place `upsert`/`mutate` (for XP/counters), and `drain_all` for batch DB flushes.
pub struct ModuleCache<K, V> {
    inner: Arc<RwLock<CacheInner<K, V>>>,
    max_entries: usize,
    default_ttl: Option<Duration>,
}

impl<K, V> Clone for ModuleCache<K, V> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            max_entries: self.max_entries,
            default_ttl: self.default_ttl,
        }
    }
}

impl<K, V> ModuleCache<K, V>
where
    K: Eq + Hash + Clone + Send + Sync + 'static,
    V: Send + Sync + 'static,
{
    pub fn new(config: CacheConfig) -> Self {
        let max_entries = config.max_entries.max(1);
        Self {
            inner: Arc::new(RwLock::new(CacheInner {
                map: HashMap::with_capacity(max_entries.min(1024)),
                order: VecDeque::with_capacity(max_entries.min(1024)),
                next_seq: 0,
            })),
            max_entries,
            default_ttl: config.default_ttl,
        }
    }

    /// Returns a cloned value if present and not expired. Lock is released immediately.
    pub fn get(&self, key: &K) -> Option<V>
    where
        V: Clone,
    {
        let now = Instant::now();
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let entry = guard.map.get(key)?;
        if entry.is_expired(now) {
            return None;
        }
        Some(entry.value.clone())
    }

    pub fn contains_key(&self, key: &K) -> bool {
        let now = Instant::now();
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        guard.map.get(key).is_some_and(|e| !e.is_expired(now))
    }

    pub fn insert(&self, key: K, value: V) {
        self.insert_internal(key, value, self.default_ttl);
    }

    /// Inserts an entry with an explicit TTL. Unrepresentably large durations (e.g. `Duration::MAX`)
    /// saturate via `Instant::checked_add` to `None` (never expires).
    pub fn insert_with_ttl(&self, key: K, value: V, ttl: Option<Duration>) {
        self.insert_internal(key, value, ttl);
    }

    fn insert_internal(&self, key: K, value: V, ttl: Option<Duration>) {
        let now = Instant::now();
        let expires_at = ttl.and_then(|d| now.checked_add(d));
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());

        if !guard.map.contains_key(&key) {
            evict_for_capacity(&mut guard, self.max_entries, now);
        }

        let seq = next_sequence(&mut guard);
        guard.order.push_back((key.clone(), seq));
        guard.map.insert(
            key,
            CacheEntry {
                value,
                expires_at,
                seq,
            },
        );

        compact_order_if_needed(&mut guard);
    }

    /// Atomically inserts `init()` if missing/expired, OR mutates the existing live value via `update(&mut v)`.
    /// Eliminates read-modify-write race conditions for XP counters and session state.
    ///
    /// Closure contract: `init` and `update` run while the cache write lock is held.
    /// Do not call back into the same `ModuleCache` (deadlock), and keep `update`
    /// panic-free so poisoned-lock recovery cannot expose partially mutated values.
    pub fn upsert<FInit, FUpdate>(&self, key: K, init: FInit, update: FUpdate)
    where
        FInit: FnOnce() -> V,
        FUpdate: FnOnce(&mut V),
    {
        self.upsert_with_ttl(key, self.default_ttl, init, update);
    }

    /// Like `upsert`, with an explicit TTL applied on insert.
    ///
    /// Closure contract: `init` and `update` run while the cache write lock is held.
    /// Do not call back into the same `ModuleCache` (deadlock), and keep `update`
    /// panic-free so poisoned-lock recovery cannot expose partially mutated values.
    pub fn upsert_with_ttl<FInit, FUpdate>(
        &self,
        key: K,
        ttl: Option<Duration>,
        init: FInit,
        update: FUpdate,
    ) where
        FInit: FnOnce() -> V,
        FUpdate: FnOnce(&mut V),
    {
        let now = Instant::now();
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());

        if let Some(entry) = guard.map.get_mut(&key) {
            if !entry.is_expired(now) {
                update(&mut entry.value);
                return;
            }
            guard.map.remove(&key);
        }

        evict_for_capacity(&mut guard, self.max_entries, now);

        let value = init();
        let seq = next_sequence(&mut guard);
        let expires_at = ttl.and_then(|d| now.checked_add(d));
        guard.order.push_back((key.clone(), seq));
        guard.map.insert(
            key,
            CacheEntry {
                value,
                expires_at,
                seq,
            },
        );

        compact_order_if_needed(&mut guard);
    }

    /// Mutates an existing live entry in place, returning `None` if missing or expired.
    ///
    /// Closure contract: `f` runs while the cache write lock is held.
    /// Do not call back into the same `ModuleCache` (deadlock), and keep `f`
    /// panic-free so poisoned-lock recovery cannot expose partially mutated values.
    pub fn mutate<F, R>(&self, key: &K, f: F) -> Option<R>
    where
        F: FnOnce(&mut V) -> R,
    {
        let now = Instant::now();
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.map.get_mut(key) {
            if !entry.is_expired(now) {
                return Some(f(&mut entry.value));
            }
            guard.map.remove(key);
        }
        None
    }

    pub fn remove(&self, key: &K) -> Option<V> {
        let now = Instant::now();
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        let entry = guard.map.remove(key)?;
        compact_order_if_needed(&mut guard);
        if entry.is_expired(now) {
            None
        } else {
            Some(entry.value)
        }
    }

    /// Atomically drains and clears all live entries from the cache (ideal for periodic batch DB flushes).
    pub fn drain_all(&self) -> Vec<(K, V)> {
        let now = Instant::now();
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        guard.order.clear();
        guard
            .map
            .drain()
            .filter_map(|(k, entry)| {
                if entry.is_expired(now) {
                    None
                } else {
                    Some((k, entry.value))
                }
            })
            .collect()
    }

    pub fn snapshot(&self) -> Vec<(K, V)>
    where
        V: Clone,
    {
        let now = Instant::now();
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        guard
            .map
            .iter()
            .filter_map(|(k, entry)| {
                if entry.is_expired(now) {
                    None
                } else {
                    Some((k.clone(), entry.value.clone()))
                }
            })
            .collect()
    }

    pub fn prune_expired(&self) -> usize {
        let now = Instant::now();
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        let before = guard.map.len();
        guard.map.retain(|_, entry| !entry.is_expired(now));
        let removed = before.saturating_sub(guard.map.len());
        if removed > 0 {
            let inner = &mut *guard;
            let map = &inner.map;
            inner
                .order
                .retain(|(k, seq)| map.get(k).is_some_and(|e| e.seq == *seq));
        }
        removed
    }

    pub fn clear(&self) {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        guard.map.clear();
        guard.order.clear();
    }

    /// Returns stored map entry count (includes lazily expired items until pruned).
    pub fn len(&self) -> usize {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        guard.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Optional background pruner that frees expired entries periodically until shell shutdown.
    pub fn spawn_pruner(
        &self,
        interval: Duration,
        mut shutdown: watch::Receiver<bool>,
    ) -> JoinHandle<()> {
        if interval.is_zero() {
            tracing::warn!("ModuleCache::spawn_pruner called with Duration::ZERO; pruner disabled");
            return tokio::spawn(async {});
        }
        let Some(first_tick) = tokio::time::Instant::now().checked_add(interval) else {
            tracing::warn!("ModuleCache::spawn_pruner interval overflows Instant; pruner disabled");
            return tokio::spawn(async {});
        };

        let cache = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval_at(first_tick, interval);
            ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

            loop {
                if *shutdown.borrow() {
                    break;
                }

                tokio::select! {
                    res = shutdown.changed() => {
                                            match res {
                                                Ok(()) if !*shutdown.borrow() => {}
                                                _ => break,
                                            }
                                        }
                    _ = ticker.tick() => {
                        let _ = cache.prune_expired();
                    }
                }
            }
        })
    }
}

fn next_sequence<K, V>(inner: &mut CacheInner<K, V>) -> u64 {
    let seq = inner.next_seq;
    inner.next_seq = inner.next_seq.wrapping_add(1);
    seq
}

fn evict_for_capacity<K: Eq + Hash + Clone, V>(
    inner: &mut CacheInner<K, V>,
    max_entries: usize,
    now: Instant,
) {
    while let Some((front_key, front_seq)) = inner.order.front().cloned() {
        let should_pop = match inner.map.get(&front_key) {
            None => true,
            Some(entry) => entry.seq != front_seq || entry.is_expired(now),
        };
        if should_pop {
            inner.order.pop_front();
            if let Some(entry) = inner.map.get(&front_key) {
                if entry.seq == front_seq && entry.is_expired(now) {
                    inner.map.remove(&front_key);
                }
            }
        } else {
            break;
        }
    }

    while inner.map.len() >= max_entries {
        let Some((oldest_key, oldest_seq)) = inner.order.pop_front() else {
            break;
        };
        if let Some(entry) = inner.map.get(&oldest_key) {
            if entry.seq == oldest_seq {
                inner.map.remove(&oldest_key);
            }
        }
    }
}

fn compact_order_if_needed<K: Eq + Hash, V>(inner: &mut CacheInner<K, V>) {
    let threshold = inner.map.len().saturating_mul(2).max(32);
    if inner.order.len() <= threshold {
        return;
    }
    let map = &inner.map;
    inner
        .order
        .retain(|(k, seq)| map.get(k).is_some_and(|e| e.seq == *seq));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicts_oldest_when_capacity_reached() {
        let cache = ModuleCache::new(CacheConfig {
            max_entries: 2,
            default_ttl: None,
        });

        cache.insert("k1", 10);
        cache.insert("k2", 20);
        cache.insert("k3", 30);

        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get(&"k1"), None);
        assert_eq!(cache.get(&"k2"), Some(20));
        assert_eq!(cache.get(&"k3"), Some(30));
    }

    #[test]
    fn overwriting_hot_key_compacts_and_keeps_other_entries() {
        let cache = ModuleCache::new(CacheConfig {
            max_entries: 2,
            default_ttl: None,
        });

        cache.insert("other", 99);
        for i in 0..200 {
            cache.insert("hot", i);
        }

        assert_eq!(cache.get(&"other"), Some(99));
        assert_eq!(cache.get(&"hot"), Some(199));
        let guard = cache.inner.read().unwrap();
        assert!(guard.order.len() <= 32);
    }

    #[test]
    fn ttl_expiration_and_prune() {
        let cache = ModuleCache::new(CacheConfig {
            max_entries: 16,
            default_ttl: Some(Duration::from_millis(25)),
        });

        cache.insert("short", "val");
        assert_eq!(cache.get(&"short"), Some("val"));

        std::thread::sleep(Duration::from_millis(45));
        assert_eq!(cache.get(&"short"), None);
        assert!(!cache.contains_key(&"short"));
        assert_eq!(cache.prune_expired(), 1);
        assert!(cache.is_empty());
    }

    #[test]
    fn upsert_and_mutate_are_atomic() {
        let cache = ModuleCache::new(CacheConfig {
            max_entries: 16,
            default_ttl: None,
        });

        cache.upsert("user_1", || 15u64, |v| *v += 15);
        assert_eq!(cache.get(&"user_1"), Some(15));

        cache.upsert("user_1", || 15u64, |v| *v += 10);
        assert_eq!(cache.get(&"user_1"), Some(25));

        let prev = cache.mutate(&"user_1", |v| {
            let old = *v;
            *v += 5;
            old
        });
        assert_eq!(prev, Some(25));
        assert_eq!(cache.get(&"user_1"), Some(30));
        assert_eq!(cache.mutate(&"missing", |v| *v), None);
    }

    #[test]
    fn drain_all_returns_only_live_entries_and_clears() {
        let cache = ModuleCache::new(CacheConfig {
            max_entries: 16,
            default_ttl: None,
        });

        cache.insert_with_ttl("live", 1, Some(Duration::from_secs(10)));
        cache.insert_with_ttl("stale", 2, Some(Duration::from_millis(15)));

        std::thread::sleep(Duration::from_millis(30));
        let drained = cache.drain_all();
        assert_eq!(drained, vec![("live", 1)]);
        assert!(cache.is_empty());
    }
    #[tokio::test]
    async fn pruner_exits_when_shutdown_sender_dropped() {
        let cache = ModuleCache::<&'static str, u32>::new(CacheConfig::default());
        let (tx, rx) = watch::channel(false);

        let pruner = cache.spawn_pruner(Duration::from_secs(60), rx);
        drop(tx);

        tokio::time::timeout(Duration::from_millis(500), pruner)
            .await
            .expect("pruner spun instead of exiting when shutdown_tx dropped")
            .unwrap();
    }

    #[test]
    fn huge_ttl_does_not_overflow_and_remove_compacts() {
        let cache = ModuleCache::new(CacheConfig {
            max_entries: 2,
            default_ttl: None,
        });

        cache.insert_with_ttl("forever".to_owned(), 1, Some(Duration::MAX));
        assert_eq!(cache.get(&"forever".to_owned()), Some(1));

        for i in 0..200 {
            let k = format!("k{i}");
            cache.insert(k.clone(), i);
            let _ = cache.remove(&k);
        }
        let guard = cache.inner.read().unwrap();
        assert!(guard.order.len() <= 32);
    }

    #[tokio::test]
    async fn pruner_handles_zero_interval_and_preset_shutdown() {
        let cache = ModuleCache::<&'static str, u32>::new(CacheConfig::default());
        let (_tx, rx) = watch::channel(true);

        let zero = cache.spawn_pruner(Duration::ZERO, rx.clone());
        tokio::time::timeout(Duration::from_millis(200), zero)
            .await
            .unwrap()
            .unwrap();

        let preset = cache.spawn_pruner(Duration::from_secs(60), rx);
        tokio::time::timeout(Duration::from_millis(200), preset)
            .await
            .expect("pruner did not exit immediately when shutdown was already true")
            .unwrap();
    }

    #[test]
    fn remove_churn_compacts_order_even_with_large_max_entries() {
        let cache = ModuleCache::new(CacheConfig {
            max_entries: 100_000,
            default_ttl: None,
        });

        for i in 0..200 {
            let k = format!("k{i}");
            cache.insert(k.clone(), i);
            let _ = cache.remove(&k);
        }

        let guard = cache.inner.read().unwrap();
        assert!(guard.order.len() <= 32);
    }
}
