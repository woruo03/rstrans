//! Two-tier translation cache combining an in-memory LRU with a dedicated SQLite worker.

use std::fmt;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

use lru::LruCache;
use rstrans_protocol::config::CacheConfig;
use rstrans_protocol::types::{CacheStatsResponse, HistoryEntry};
use tokio::sync::oneshot;

use crate::error::CacheError;
use crate::key::CacheKey;
use crate::worker::{
    HistoryInsert, LookupRequest, PutRecord, WorkerCommand, is_expired, spawn_worker,
};

pub use crate::worker::CacheBackend;

pub(crate) trait Clock: Send + Sync {
    fn now_secs(&self) -> i64;
}

#[derive(Debug)]
struct SystemClock;

impl Clock for SystemClock {
    fn now_secs(&self) -> i64 {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |dur| dur.as_secs());
        i64::try_from(secs).unwrap_or(i64::MAX)
    }
}

struct L1Entry {
    translated: String,
    created_at: i64,
}

struct L1State {
    cache: LruCache<String, L1Entry>,
    cap: Option<NonZeroUsize>,
    config: CacheConfig,
}

impl L1State {
    fn new(config: CacheConfig) -> Self {
        let cap = NonZeroUsize::new(config.max_memory_entries);
        let cache = cap.map_or_else(LruCache::unbounded, LruCache::new);
        Self { cache, cap, config }
    }

    fn insert(&mut self, digest: String, translated: String, created_at: i64) {
        if self.cap.is_none() {
            return;
        }
        let _ = self.cache.put(
            digest,
            L1Entry {
                translated,
                created_at,
            },
        );
    }

    fn apply_config(&mut self, new_config: CacheConfig) {
        let new_cap = NonZeroUsize::new(new_config.max_memory_entries);
        match (self.cap, new_cap) {
            (_, None) => {
                self.cache.clear();
            }
            (None, Some(cap)) => {
                self.cache = LruCache::new(cap);
            }
            (Some(old), Some(cap)) if old != cap => {
                self.cache.resize(cap);
            }
            (Some(_), Some(_)) => {}
        }
        self.cap = new_cap;
        self.config = new_config;
    }
}

struct Inner {
    l1: Mutex<L1State>,
    worker_tx: mpsc::Sender<WorkerCommand>,
    worker_handle: Mutex<Option<JoinHandle<()>>>,
    closed: AtomicBool,
    hits: AtomicU64,
    misses: AtomicU64,
    clock: Arc<dyn Clock>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            let _ = self.worker_tx.send(WorkerCommand::Shutdown { reply: None });
        }
    }
}

/// Cheaply cloneable two-tier translation cache (L1 LRU + L2 SQLite) and history store.
#[derive(Clone)]
pub struct TranslationCache {
    inner: Arc<Inner>,
}

impl fmt::Debug for TranslationCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let memory_entries = self.inner.l1.lock().map_or(0, |g| g.cache.len());
        f.debug_struct("TranslationCache")
            .field("memory_entries", &memory_entries)
            .field("hits", &self.inner.hits.load(Ordering::Relaxed))
            .field("misses", &self.inner.misses.load(Ordering::Relaxed))
            .field("closed", &self.inner.closed.load(Ordering::Relaxed))
            .finish()
    }
}

impl TranslationCache {
    /// Open a translation cache backed by the specified SQLite backend and configuration.
    pub fn open(backend: CacheBackend, config: CacheConfig) -> Result<Self, CacheError> {
        Self::open_with_clock(backend, config, Arc::new(SystemClock))
    }

    pub(crate) fn open_with_clock(
        backend: CacheBackend,
        config: CacheConfig,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, CacheError> {
        let (worker_tx, handle) = spawn_worker(backend)?;
        Ok(Self {
            inner: Arc::new(Inner {
                l1: Mutex::new(L1State::new(config)),
                worker_tx,
                worker_handle: Mutex::new(Some(handle)),
                closed: AtomicBool::new(false),
                hits: AtomicU64::new(0),
                misses: AtomicU64::new(0),
                clock,
            }),
        })
    }

    /// Look up a single key in L1 and then L2, promoting L2 hits into L1 and enforcing TTL.
    pub async fn get(&self, key: &CacheKey) -> Result<Option<String>, CacheError> {
        let mut results = self.get_batch(std::slice::from_ref(key)).await?;
        Ok(results.pop().flatten())
    }

    /// Store a single translation in both L1 and L2, enforcing `max_disk_entries` eviction.
    pub async fn put(&self, key: &CacheKey, translated: &str) -> Result<(), CacheError> {
        self.put_batch(&[(key, translated)]).await
    }

    /// Look up multiple keys in order, checking L1 first and batching L2 misses into one query.
    pub async fn get_batch(&self, keys: &[CacheKey]) -> Result<Vec<Option<String>>, CacheError> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        self.ensure_open()?;

        let now_secs = self.inner.clock.now_secs();
        let digests: Vec<String> = keys.iter().map(CacheKey::digest).collect();
        let mut results: Vec<Option<String>> = vec![None; keys.len()];
        let mut pending = Vec::new();
        let mut l1_hits: u64 = 0;

        let ttl_days = {
            let mut l1 = self.lock_l1()?;
            if !l1.config.enabled {
                return Ok(results);
            }
            let ttl_days = l1.config.ttl_days;
            for (index, digest) in digests.into_iter().enumerate() {
                if let Some(entry) = l1.cache.get(&digest) {
                    if is_expired(entry.created_at, now_secs, ttl_days) {
                        let _ = l1.cache.pop(&digest);
                        pending.push(LookupRequest { index, digest });
                    } else {
                        results[index] = Some(entry.translated.clone());
                        l1_hits = l1_hits.saturating_add(1);
                    }
                } else {
                    pending.push(LookupRequest { index, digest });
                }
            }
            ttl_days
        };

        if pending.is_empty() {
            self.inner.hits.fetch_add(l1_hits, Ordering::Relaxed);
            return Ok(results);
        }

        let pending_len = u64::try_from(pending.len()).unwrap_or(u64::MAX);
        let l2_hits = self
            .send_command(|reply| WorkerCommand::GetBatch {
                lookups: pending,
                now_secs,
                ttl_days,
                reply,
            })
            .await?;

        let l2_hit_count = u64::try_from(l2_hits.len()).unwrap_or(u64::MAX);
        let miss_count = pending_len.saturating_sub(l2_hit_count);

        {
            let mut l1 = self.lock_l1()?;
            for hit in l2_hits {
                if l1.config.enabled {
                    l1.insert(hit.digest, hit.translated.clone(), hit.created_at);
                }
                if let Some(slot) = results.get_mut(hit.index) {
                    *slot = Some(hit.translated);
                }
            }
        }

        let total_hits = l1_hits.saturating_add(l2_hit_count);
        if total_hits > 0 {
            self.inner.hits.fetch_add(total_hits, Ordering::Relaxed);
        }
        if miss_count > 0 {
            self.inner.misses.fetch_add(miss_count, Ordering::Relaxed);
        }
        Ok(results)
    }

    /// Store multiple translations in L1 and commit them to L2 in a single transaction.
    pub async fn put_batch(&self, items: &[(&CacheKey, &str)]) -> Result<(), CacheError> {
        if items.is_empty() {
            return Ok(());
        }
        self.ensure_open()?;

        let now_secs = self.inner.clock.now_secs();
        let mut records = Vec::with_capacity(items.len());

        let max_disk_entries = {
            let mut l1 = self.lock_l1()?;
            if !l1.config.enabled {
                return Ok(());
            }
            for (key, translated) in items {
                let digest = key.digest();
                l1.insert(digest.clone(), (*translated).to_owned(), now_secs);
                records.push(PutRecord {
                    digest,
                    provider_id: key.provider_id.clone(),
                    source_lang: key.source_lang.clone(),
                    target_lang: key.target_lang.clone(),
                    mode: key.mode.clone(),
                    translated: (*translated).to_owned(),
                });
            }
            l1.config.max_disk_entries
        };

        self.send_command(|reply| WorkerCommand::PutBatch {
            records,
            now_secs,
            max_disk_entries,
            reply,
        })
        .await
    }

    /// Return current L1/L2 entry counts, hit/miss counters, history count, and DB size.
    pub async fn stats(&self) -> Result<CacheStatsResponse, CacheError> {
        self.ensure_open()?;
        let disk = self
            .send_command(|reply| WorkerCommand::Stats { reply })
            .await?;
        let memory_entries = self.lock_l1()?.cache.len();
        Ok(CacheStatsResponse {
            memory_entries,
            disk_entries: disk.disk_entries,
            hits: self.inner.hits.load(Ordering::Relaxed),
            misses: self.inner.misses.load(Ordering::Relaxed),
            history_entries: disk.history_entries,
            db_size_bytes: disk.db_size_bytes,
        })
    }

    /// Clear all cached translations from L1 and L2 and reset hit/miss counters.
    pub async fn clear(&self) -> Result<(), CacheError> {
        self.ensure_open()?;
        self.lock_l1()?.cache.clear();
        self.inner.hits.store(0, Ordering::Relaxed);
        self.inner.misses.store(0, Ordering::Relaxed);
        self.send_command(|reply| WorkerCommand::ClearTranslations { reply })
            .await
    }

    /// Append a translation entry to persistent history and prune entries beyond `max_entries`.
    pub async fn record_history(
        &self,
        source_text: &str,
        translated_text: &str,
        source_lang: &str,
        target_lang: &str,
        provider_id: &str,
        max_entries: usize,
    ) -> Result<(), CacheError> {
        self.ensure_open()?;
        let entry = HistoryInsert {
            source_text: source_text.to_owned(),
            translated_text: translated_text.to_owned(),
            source_lang: source_lang.to_owned(),
            target_lang: target_lang.to_owned(),
            provider_id: provider_id.to_owned(),
            max_entries,
            now_secs: self.inner.clock.now_secs(),
        };
        self.send_command(|reply| WorkerCommand::RecordHistory { entry, reply })
            .await
    }

    /// List recorded history entries newest first, optionally filtered by substring match.
    pub async fn list_history(
        &self,
        query: Option<&str>,
        limit: usize,
    ) -> Result<Vec<HistoryEntry>, CacheError> {
        self.ensure_open()?;
        let query = query.map(ToOwned::to_owned);
        self.send_command(|reply| WorkerCommand::ListHistory {
            query,
            limit,
            reply,
        })
        .await
    }

    /// Delete all entries from the persistent history table.
    pub async fn clear_history(&self) -> Result<(), CacheError> {
        self.ensure_open()?;
        self.send_command(|reply| WorkerCommand::ClearHistory { reply })
            .await
    }

    /// Apply a new [`CacheConfig`], resizing L1 and enforcing the new `max_disk_entries` limit.
    pub async fn update_config(&self, cfg: CacheConfig) -> Result<(), CacheError> {
        self.ensure_open()?;
        let max_disk_entries = cfg.max_disk_entries;
        self.lock_l1()?.apply_config(cfg);
        self.send_command(|reply| WorkerCommand::EnforceMaxDisk {
            max_disk_entries,
            reply,
        })
        .await
    }

    /// Flush the WAL checkpoint, stop the SQLite worker thread, and join it cleanly.
    pub async fn shutdown(&self) -> Result<(), CacheError> {
        if self.inner.closed.swap(true, Ordering::SeqCst) {
            return Ok(());
        }

        let (reply_tx, reply_rx) = oneshot::channel();
        let send_result = self.inner.worker_tx.send(WorkerCommand::Shutdown {
            reply: Some(reply_tx),
        });
        let checkpoint_result = if send_result.is_ok() {
            reply_rx.await.map_err(|_| CacheError::WorkerClosed)?
        } else {
            Ok(())
        };

        let handle = self
            .inner
            .worker_handle
            .lock()
            .map_err(|_| CacheError::LockPoisoned)?
            .take();
        if let Some(handle) = handle {
            tokio::task::spawn_blocking(move || handle.join())
                .await
                .map_err(|_| CacheError::WorkerPanicked)?
                .map_err(|_| CacheError::WorkerPanicked)?;
        }

        checkpoint_result
    }

    fn ensure_open(&self) -> Result<(), CacheError> {
        if self.inner.closed.load(Ordering::Relaxed) {
            Err(CacheError::WorkerClosed)
        } else {
            Ok(())
        }
    }

    fn lock_l1(&self) -> Result<std::sync::MutexGuard<'_, L1State>, CacheError> {
        self.inner.l1.lock().map_err(|_| CacheError::LockPoisoned)
    }

    async fn send_command<T, F>(&self, build: F) -> Result<T, CacheError>
    where
        F: FnOnce(oneshot::Sender<Result<T, CacheError>>) -> WorkerCommand,
    {
        let (tx, rx) = oneshot::channel();
        self.inner
            .worker_tx
            .send(build(tx))
            .map_err(|_| CacheError::WorkerClosed)?;
        rx.await.map_err(|_| CacheError::WorkerClosed)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicI64;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct MockClock(AtomicI64);

    impl MockClock {
        fn new(initial: i64) -> Self {
            Self(AtomicI64::new(initial))
        }

        fn advance(&self, secs: i64) {
            self.0.fetch_add(secs, Ordering::SeqCst);
        }
    }

    impl Clock for MockClock {
        fn now_secs(&self) -> i64 {
            self.0.load(Ordering::SeqCst)
        }
    }

    struct TempDbPath(PathBuf);

    impl TempDbPath {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let pid = std::process::id();
            let path = std::env::temp_dir()
                .join(format!("rstrans-cache-test-{label}-{pid}-{nanos}"))
                .join("cache.sqlite");
            Self(path)
        }

        fn path(&self) -> &PathBuf {
            &self.0
        }
    }

    impl Drop for TempDbPath {
        fn drop(&mut self) {
            if let Some(dir) = self.0.parent() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }

    fn key(text: &str) -> CacheKey {
        CacheKey::new("google2", "en", "zh-CN", "hover", text)
    }

    #[tokio::test]
    async fn lru_hit_promotion_and_capacity_eviction() {
        let cfg = CacheConfig {
            enabled: true,
            max_memory_entries: 2,
            max_disk_entries: 0,
            ttl_days: 30,
        };
        let cache = TranslationCache::open(CacheBackend::InMemory, cfg).unwrap();

        cache.put(&key("one"), "一").await.unwrap();
        cache.put(&key("two"), "二").await.unwrap();
        // Access "one" so "two" becomes the LRU entry.
        assert_eq!(
            cache.get(&key("one")).await.unwrap().as_deref(),
            Some("一"),
            "expected L1 hit"
        );

        cache.put(&key("three"), "三").await.unwrap();
        assert_eq!(
            cache.get(&key("two")).await.unwrap(),
            None,
            "LRU entry should be evicted"
        );
        assert_eq!(
            cache.get(&key("one")).await.unwrap().as_deref(),
            Some("一"),
            "promoted entry should stay"
        );
        assert_eq!(
            cache.get(&key("three")).await.unwrap().as_deref(),
            Some("三"),
            "newest entry should stay"
        );

        let stats = cache.stats().await.unwrap();
        assert_eq!(stats.memory_entries, 2, "memory entries capped at 2");
        assert_eq!(stats.disk_entries, 0, "disk entries disabled");
        assert_eq!(stats.hits, 3, "three L1 hits");
        assert_eq!(stats.misses, 1, "one eviction miss");

        cache.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn sqlite_persistence_across_reopen() {
        let temp = TempDbPath::new("persist");
        let cfg = CacheConfig {
            enabled: true,
            max_memory_entries: 16,
            max_disk_entries: 100,
            ttl_days: 30,
        };

        let cache =
            TranslationCache::open(CacheBackend::Persistent(temp.path().clone()), cfg.clone())
                .unwrap();
        cache.put(&key("hello"), "你好").await.unwrap();
        cache
            .record_history("hello", "你好", "en", "zh-CN", "google2", 10)
            .await
            .unwrap();
        cache.shutdown().await.unwrap();

        let reopened =
            TranslationCache::open(CacheBackend::Persistent(temp.path().clone()), cfg).unwrap();
        assert_eq!(
            reopened.stats().await.unwrap().memory_entries,
            0,
            "L1 starts empty after reopen"
        );
        assert_eq!(
            reopened.stats().await.unwrap().disk_entries,
            1,
            "L2 persisted entry"
        );
        assert_eq!(
            reopened.get(&key("hello")).await.unwrap().as_deref(),
            Some("你好"),
            "L2 hit should return persisted value"
        );
        assert_eq!(
            reopened.stats().await.unwrap().memory_entries,
            1,
            "L2 hit promotes to L1"
        );

        let history = reopened.list_history(None, 10).await.unwrap();
        assert_eq!(history.len(), 1, "history should persist across reopen");
        assert_eq!(history[0].translated_text, "你好", "history value mismatch");
        assert!(
            reopened.stats().await.unwrap().db_size_bytes > 0,
            "db file size should be non-zero"
        );

        reopened.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn ttl_expiry_evicts_from_l1_and_l2() {
        let clock = Arc::new(MockClock::new(1_000_000));
        let cfg = CacheConfig {
            enabled: true,
            max_memory_entries: 10,
            max_disk_entries: 10,
            ttl_days: 1,
        };
        let clock_dyn: Arc<dyn Clock> = Arc::<MockClock>::clone(&clock);
        let cache =
            TranslationCache::open_with_clock(CacheBackend::InMemory, cfg, clock_dyn).unwrap();

        cache.put(&key("fresh"), "新").await.unwrap();
        clock.advance(86_399);
        assert_eq!(
            cache.get(&key("fresh")).await.unwrap().as_deref(),
            Some("新"),
            "still valid before TTL"
        );

        clock.advance(1);
        assert_eq!(
            cache.get(&key("fresh")).await.unwrap(),
            None,
            "expired at exact TTL boundary"
        );

        let stats = cache.stats().await.unwrap();
        assert_eq!(stats.memory_entries, 0, "expired entry removed from L1");
        assert_eq!(stats.disk_entries, 0, "expired entry deleted from L2");
        assert_eq!(stats.hits, 1, "one hit before expiry");
        assert_eq!(stats.misses, 1, "one miss after expiry");

        cache.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn max_disk_entries_evicts_least_recently_accessed() {
        let clock = Arc::new(MockClock::new(1_000));
        let cfg = CacheConfig {
            enabled: true,
            max_memory_entries: 0,
            max_disk_entries: 2,
            ttl_days: 30,
        };
        let clock_dyn: Arc<dyn Clock> = Arc::<MockClock>::clone(&clock);
        let cache =
            TranslationCache::open_with_clock(CacheBackend::InMemory, cfg, clock_dyn).unwrap();

        cache.put(&key("a"), "A").await.unwrap();
        clock.advance(10);
        cache.put(&key("b"), "B").await.unwrap();
        clock.advance(10);
        // Touch "a" on L2 so "b" is now least recently accessed.
        assert_eq!(
            cache.get(&key("a")).await.unwrap().as_deref(),
            Some("A"),
            "expected L2 hit for a"
        );
        clock.advance(10);
        cache.put(&key("c"), "C").await.unwrap();

        assert_eq!(
            cache.get(&key("b")).await.unwrap(),
            None,
            "b should be evicted from L2"
        );
        assert_eq!(
            cache.get(&key("a")).await.unwrap().as_deref(),
            Some("A"),
            "a should remain in L2"
        );
        assert_eq!(
            cache.get(&key("c")).await.unwrap().as_deref(),
            Some("C"),
            "c should remain in L2"
        );
        assert_eq!(
            cache.stats().await.unwrap().disk_entries,
            2,
            "disk entries capped at 2"
        );

        cache.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn get_batch_and_put_batch_mixed_l1_l2_miss() {
        let temp = TempDbPath::new("batch");
        let cfg = CacheConfig {
            enabled: true,
            max_memory_entries: 10,
            max_disk_entries: 100,
            ttl_days: 30,
        };

        let cache =
            TranslationCache::open(CacheBackend::Persistent(temp.path().clone()), cfg.clone())
                .unwrap();
        let k_l2 = key("from-l2");
        let k_l1 = key("from-l1");
        let k_miss = key("missing");
        cache.put(&k_l2, "来自L2").await.unwrap();
        cache.shutdown().await.unwrap();

        let cache =
            TranslationCache::open(CacheBackend::Persistent(temp.path().clone()), cfg).unwrap();
        let batch_one = key("batch-1");
        let batch_two = key("batch-2");
        cache
            .put_batch(&[
                (&k_l1, "来自L1"),
                (&batch_one, "批量1"),
                (&batch_two, "批量2"),
            ])
            .await
            .unwrap();

        let results = cache
            .get_batch(&[
                k_l1.clone(),
                k_l2.clone(),
                k_miss.clone(),
                batch_one.clone(),
            ])
            .await
            .unwrap();
        assert_eq!(
            results,
            vec![
                Some("来自L1".to_owned()),
                Some("来自L2".to_owned()),
                None,
                Some("批量1".to_owned()),
            ],
            "mixed batch lookup should return hits in request order"
        );

        let stats = cache.stats().await.unwrap();
        assert_eq!(stats.hits, 3, "two L1 hits + one L2 hit");
        assert_eq!(stats.misses, 1, "one missing key");
        assert_eq!(stats.memory_entries, 4, "L2 hit should be promoted into L1");

        cache.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn history_record_prune_search_and_clear() {
        let clock = Arc::new(MockClock::new(500));
        let clock_dyn: Arc<dyn Clock> = Arc::<MockClock>::clone(&clock);
        let cache = TranslationCache::open_with_clock(
            CacheBackend::InMemory,
            CacheConfig::default(),
            clock_dyn,
        )
        .unwrap();

        cache
            .record_history("First alpha", "第一个阿尔法", "en", "zh-CN", "google2", 3)
            .await
            .unwrap();
        clock.advance(1);
        cache
            .record_history("Second Beta", "第二个贝塔", "en", "zh-CN", "bing", 3)
            .await
            .unwrap();
        clock.advance(1);
        cache
            .record_history("Third GAMMA", "第三个伽马", "en", "zh-CN", "google2", 3)
            .await
            .unwrap();
        clock.advance(1);
        cache
            .record_history("Fourth beta extra", "第四个", "en", "zh-CN", "google2", 3)
            .await
            .unwrap();

        let all = cache.list_history(None, 10).await.unwrap();
        assert_eq!(all.len(), 3, "history should prune to max_entries=3");
        assert_eq!(
            all[0].source_text, "Fourth beta extra",
            "newest entry first"
        );
        assert_eq!(all[2].source_text, "Second Beta", "oldest entry was pruned");

        let by_source = cache.list_history(Some("BETA"), 10).await.unwrap();
        assert_eq!(
            by_source.len(),
            2,
            "case-insensitive source substring match"
        );
        assert_eq!(
            by_source[0].source_text, "Fourth beta extra",
            "newest match first"
        );

        let by_target = cache.list_history(Some("伽马"), 10).await.unwrap();
        assert_eq!(by_target.len(), 1, "translated text substring match");
        assert_eq!(
            by_target[0].source_text, "Third GAMMA",
            "matched expected row"
        );

        let limited = cache.list_history(None, 1).await.unwrap();
        assert_eq!(limited.len(), 1, "limit should cap returned entries");

        cache.clear_history().await.unwrap();
        assert!(
            cache.list_history(None, 10).await.unwrap().is_empty(),
            "history should be empty after clear"
        );
        assert_eq!(
            cache.stats().await.unwrap().history_entries,
            0,
            "stats history count should be 0"
        );

        cache.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn clear_resets_translations_and_counters() {
        let cache = TranslationCache::open(CacheBackend::InMemory, CacheConfig::default()).unwrap();
        cache.put(&key("hello"), "你好").await.unwrap();
        assert_eq!(
            cache.get(&key("hello")).await.unwrap().as_deref(),
            Some("你好"),
            "expected hit"
        );
        assert_eq!(
            cache.get(&key("absent")).await.unwrap(),
            None,
            "expected miss"
        );
        cache
            .record_history("hello", "你好", "en", "zh-CN", "google2", 10)
            .await
            .unwrap();

        cache.clear().await.unwrap();
        let stats = cache.stats().await.unwrap();
        assert_eq!(stats.memory_entries, 0, "L1 cleared");
        assert_eq!(stats.disk_entries, 0, "L2 cleared");
        assert_eq!(stats.hits, 0, "hits reset on clear");
        assert_eq!(stats.misses, 0, "misses reset on clear");
        assert_eq!(stats.history_entries, 1, "history preserved on cache clear");

        cache.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn update_config_resizes_l1_and_trims_disk() {
        let cfg = CacheConfig {
            enabled: true,
            max_memory_entries: 10,
            max_disk_entries: 10,
            ttl_days: 30,
        };
        let cache = TranslationCache::open(CacheBackend::InMemory, cfg).unwrap();

        for i in 0..5 {
            cache
                .put(&key(&format!("k{i}")), &format!("v{i}"))
                .await
                .unwrap();
        }
        assert_eq!(
            cache.stats().await.unwrap().memory_entries,
            5,
            "5 items in L1"
        );
        assert_eq!(
            cache.stats().await.unwrap().disk_entries,
            5,
            "5 items in L2"
        );

        cache
            .update_config(CacheConfig {
                enabled: true,
                max_memory_entries: 2,
                max_disk_entries: 3,
                ttl_days: 30,
            })
            .await
            .unwrap();
        let stats = cache.stats().await.unwrap();
        assert_eq!(stats.memory_entries, 2, "L1 resized to 2");
        assert_eq!(stats.disk_entries, 3, "L2 trimmed to 3");

        cache
            .update_config(CacheConfig {
                enabled: false,
                max_memory_entries: 2,
                max_disk_entries: 3,
                ttl_days: 30,
            })
            .await
            .unwrap();
        assert_eq!(
            cache.get(&key("k4")).await.unwrap(),
            None,
            "disabled cache returns None"
        );
        cache.put(&key("ignored"), "忽略").await.unwrap();
        assert_eq!(
            cache.stats().await.unwrap().disk_entries,
            3,
            "disabled cache ignores puts"
        );

        cache.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn concurrent_multi_task_reads_and_writes() {
        let cache = TranslationCache::open(
            CacheBackend::InMemory,
            CacheConfig {
                enabled: true,
                max_memory_entries: 64,
                max_disk_entries: 256,
                ttl_days: 30,
            },
        )
        .unwrap();

        let mut handles = Vec::new();
        for task_id in 0..8_u32 {
            let cache = cache.clone();
            handles.push(tokio::spawn(async move {
                for item in 0..25_u32 {
                    let k = CacheKey::new(
                        "google2",
                        "en",
                        "zh-CN",
                        "viewport",
                        format!("t{task_id}-i{item}"),
                    );
                    let val = format!("v{task_id}-{item}");
                    cache.put(&k, &val).await.unwrap();
                    let got = cache.get(&k).await.unwrap();
                    assert_eq!(
                        got.as_deref(),
                        Some(val.as_str()),
                        "concurrent read-after-write mismatch"
                    );
                }
            }));
        }

        for handle in handles {
            handle.await.unwrap();
        }

        let stats = cache.stats().await.unwrap();
        assert_eq!(
            stats.disk_entries, 200,
            "all 200 concurrent writes persisted"
        );
        assert_eq!(stats.hits, 200, "all 200 read-after-write checks hit");
        assert_eq!(stats.misses, 0, "no unexpected misses");

        cache.shutdown().await.unwrap();
        assert!(
            cache.shutdown().await.is_ok(),
            "double shutdown is idempotent"
        );
        assert!(
            matches!(
                cache.get(&key("after")).await,
                Err(CacheError::WorkerClosed)
            ),
            "operations after shutdown return WorkerClosed"
        );
    }
}
