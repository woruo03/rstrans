//! Adapter implementing `rstrans_engine::TranslationStore` on top of `rstrans_cache::TranslationCache`.

use rstrans_cache::{CacheKey, TranslationCache};
use rstrans_engine::error::EngineError;
use rstrans_engine::store::{BoxFuture, StoreEntry, StoreKey, TranslationStore};

/// Convert an engine [`StoreKey`] into a cache [`CacheKey`], isolated per provider fingerprint, mode, and glossary.
pub(crate) fn to_cache_key(key: &StoreKey) -> CacheKey {
    CacheKey::new(
        &key.provider_id,
        &key.source_lang,
        &key.target_lang,
        key.mode.as_str(),
        &key.text,
    )
    .with_provider_fingerprint(&key.provider_fingerprint)
    .with_glossary_hash(&key.glossary_hash)
}

/// Thread-safe adapter wrapping [`TranslationCache`] for [`rstrans_engine::TranslationEngine`].
#[derive(Debug, Clone)]
pub(crate) struct CacheStoreAdapter {
    cache: TranslationCache,
}

impl CacheStoreAdapter {
    pub(crate) fn new(cache: TranslationCache) -> Self {
        Self { cache }
    }
}

impl TranslationStore for CacheStoreAdapter {
    fn get_batch<'a>(
        &'a self,
        keys: &'a [StoreKey],
    ) -> BoxFuture<'a, Result<Vec<Option<String>>, EngineError>> {
        let cache = self.cache.clone();
        let cache_keys: Vec<CacheKey> = keys.iter().map(to_cache_key).collect();
        Box::pin(async move {
            cache
                .get_batch(&cache_keys)
                .await
                .map_err(|err| EngineError::Store(err.to_string()))
        })
    }

    fn put_batch<'a>(
        &'a self,
        entries: &'a [StoreEntry],
    ) -> BoxFuture<'a, Result<(), EngineError>> {
        let cache = self.cache.clone();
        let pairs: Vec<(CacheKey, String)> = entries
            .iter()
            .map(|entry| (to_cache_key(&entry.key), entry.translation.clone()))
            .collect();
        Box::pin(async move {
            cache
                .put_batch_owned(pairs)
                .await
                .map_err(|err| EngineError::Store(err.to_string()))
        })
    }
}
