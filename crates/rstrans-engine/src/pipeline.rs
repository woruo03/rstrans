//! Core `TranslationEngine` orchestrating 6-layer anti-429 protection and dynamic
//! ordered provider failover.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Instant;

use rstrans_protocol::config::{BatchConfig, ProviderConfig, ProviderType, RuntimeConfig};
use rstrans_protocol::types::{
    CircuitBreakerStateKind, ProviderStatus, ProviderTestResponse, ProviderTestResult,
    StatusNotification, VarNameResponse,
};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::circuit::{CircuitBreaker, Clock, ProviderEnabled, SystemClock, Transition};
use crate::dedup::SingleFlight;
use crate::error::EngineError;
use crate::glossary::Glossary;
use crate::lang::{is_noise_text, is_target_language};
use crate::naming::generate_candidates;
use crate::protect::{ProtectedText, protect, restore};
use crate::providers::{
    TranslateMode, TranslationProvider, build_provider, provider_config_fingerprint,
};
use crate::rate_limit::RateLimiter;
use crate::store::{StoreEntry, StoreKey, TranslationStore};

const STATUS_CHANNEL_CAPACITY: usize = 64;
const DEFAULT_COOLDOWN_FALLBACK_SECS: u64 = 1;
const TEST_PROBE_TEXT: &str = "Hello world";

/// Controls whether items already written in the target language are skipped without network calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SkipTargetLang {
    /// Skip segments already detected as the target language.
    #[default]
    Enabled,
    /// Always translate segments even if they appear to match the target language.
    Disabled,
}

impl From<bool> for SkipTargetLang {
    fn from(enabled: bool) -> Self {
        if enabled {
            Self::Enabled
        } else {
            Self::Disabled
        }
    }
}

struct DispatchContext<'a> {
    source_lang: &'a str,
    target_lang: &'a str,
    glossary: &'a Glossary,
    mode: TranslateMode,
}

/// Request payload for [`TranslationEngine::translate_batch`].
#[derive(Debug, Clone)]
pub struct BatchTranslateRequest {
    /// Source strings to translate (order is preserved in the response).
    pub items: Vec<String>,
    /// Optional source language override (defaults to `config.languages.source`).
    pub source_lang: Option<String>,
    /// Optional target language override (defaults to `config.languages.target`).
    pub target_lang: Option<String>,
    /// Whether to skip items already written in the target language.
    pub skip_target_lang: SkipTargetLang,
    /// Translation prompt mode (standard or variable-name phrasing).
    pub mode: TranslateMode,
}

/// Per-item output inside [`BatchTranslateResult`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchTranslateItem {
    /// Final translated text (or original text when skipped/noise).
    pub text: String,
    /// Provider ID that served the translation (`"cache"`, `"skip"`, or a provider ID).
    pub provider_id: String,
    /// Whether the result came from [`TranslationStore`].
    pub from_cache: bool,
    /// Whether translation was skipped (noise or already in target language).
    pub skipped: bool,
}

/// Aggregated result of [`TranslationEngine::translate_batch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchTranslateResult {
    /// Results positionally aligned with [`BatchTranslateRequest::items`].
    pub items: Vec<BatchTranslateItem>,
    /// Number of items served from cache.
    pub cache_hits: usize,
    /// Number of items translated via upstream provider calls.
    pub network_translated: usize,
    /// Number of items skipped locally (noise or target language).
    pub skipped_count: usize,
}

#[derive(Debug, Clone)]
struct ProviderSlot {
    id: String,
    provider_type: ProviderType,
    enabled: ProviderEnabled,
    fingerprint: String,
    provider: Option<Arc<dyn TranslationProvider>>,
    init_error: Option<String>,
    batch: BatchConfig,
    circuit: CircuitBreaker,
    limiter: RateLimiter,
}

impl ProviderSlot {
    fn status(&self) -> ProviderStatus {
        let mut st = self
            .circuit
            .status(&self.id, self.provider_type, self.enabled);
        if st.last_error.is_none()
            && let Some(err) = &self.init_error
        {
            st.last_error = Some(err.clone());
        }
        st
    }
}

#[derive(Debug)]
struct EngineState {
    config: RuntimeConfig,
    glossary: Glossary,
    slots: Vec<ProviderSlot>,
}

#[derive(Debug)]
struct EngineInner {
    state: RwLock<EngineState>,
    store: Arc<dyn TranslationStore>,
    clock: Arc<dyn Clock>,
    dedup: SingleFlight<(String, String)>,
    status_tx: broadcast::Sender<StatusNotification>,
}

/// Cloneable, thread-safe translation engine implementing:
/// 1. Noise/target-language skip
/// 2. Cache-before-circuit lookup
/// 3. Single-flight in-flight deduplication
/// 4. Per-provider bulkhead + cancellable token bucket
/// 5. Per-provider 3-state circuit breaker with single-probe `HalfOpen`
/// 6. Dynamic ordered provider failover
#[derive(Debug, Clone)]
pub struct TranslationEngine {
    inner: Arc<EngineInner>,
}

// Compile-time guarantee that TranslationEngine is Send + Sync.
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<TranslationEngine>();
};

impl TranslationEngine {
    /// Construct a new [`TranslationEngine`] with the default [`SystemClock`].
    pub fn new(
        config: RuntimeConfig,
        store: Arc<dyn TranslationStore>,
    ) -> Result<Self, EngineError> {
        Self::with_clock(config, store, Arc::new(SystemClock))
    }

    /// Construct a new [`TranslationEngine`] with an injectable [`Clock`].
    pub fn with_clock(
        config: RuntimeConfig,
        store: Arc<dyn TranslationStore>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, EngineError> {
        let glossary = Glossary::from_config(&config.glossary);
        let slots = build_slots(&config, &HashMap::new(), &clock).0;
        let (status_tx, _rx) = broadcast::channel(STATUS_CHANNEL_CAPACITY);

        Ok(Self {
            inner: Arc::new(EngineInner {
                state: RwLock::new(EngineState {
                    config,
                    glossary,
                    slots,
                }),
                store,
                clock,
                dedup: SingleFlight::new(),
                status_tx,
            }),
        })
    }

    /// Subscribe to status notifications emitted whenever any circuit breaker transitions.
    pub fn subscribe_status(&self) -> broadcast::Receiver<StatusNotification> {
        self.inner.status_tx.subscribe()
    }

    /// Return the current health snapshot for all configured providers (enabled and disabled).
    pub fn provider_statuses(&self) -> Vec<ProviderStatus> {
        let state = read_unpoisoned(&self.inner.state);
        state.slots.iter().map(ProviderSlot::status).collect()
    }

    /// Build a complete [`StatusNotification`] reflecting current breaker states.
    pub fn status_snapshot(&self) -> StatusNotification {
        let providers = self.provider_statuses();
        build_status_notification(providers)
    }

    /// Reset all circuit breakers to `Closed` and broadcast a status update.
    pub fn reset_all_breakers(&self) {
        let any_changed = {
            let state = read_unpoisoned(&self.inner.state);
            let mut changed = false;
            for slot in &state.slots {
                if slot.circuit.reset() != Transition::Unchanged {
                    changed = true;
                }
            }
            changed
        };
        if any_changed {
            self.emit_status();
        }
    }

    /// Hot-reload runtime configuration, preserving breaker state for unchanged providers.
    ///
    /// Returns the IDs of providers whose circuit breakers were reset because their
    /// connection/auth settings (`type`, `mirror`, `base_url`, `model`, `api_key`, `proxy`) changed.
    pub fn update_config(&self, config: RuntimeConfig) -> Result<Vec<String>, EngineError> {
        let reset_ids = {
            let mut state = write_unpoisoned(&self.inner.state);
            let existing: HashMap<String, ProviderSlot> = state
                .slots
                .drain(..)
                .map(|slot| (slot.id.clone(), slot))
                .collect();
            let (new_slots, reset_ids) = build_slots(&config, &existing, &self.inner.clock);
            state.glossary = Glossary::from_config(&config.glossary);
            state.config = config;
            state.slots = new_slots;
            reset_ids
        };
        self.emit_status();
        Ok(reset_ids)
    }

    /// Translate a single string using the configured provider order and cache.
    pub async fn translate_single(
        &self,
        text: &str,
        source_lang: Option<&str>,
        target_lang: Option<&str>,
        skip_target_lang: SkipTargetLang,
        cancel: CancellationToken,
    ) -> Result<BatchTranslateItem, EngineError> {
        let mut res = self
            .translate_batch(
                BatchTranslateRequest {
                    items: vec![text.to_owned()],
                    source_lang: source_lang.map(str::to_owned),
                    target_lang: target_lang.map(str::to_owned),
                    skip_target_lang,
                    mode: TranslateMode::Standard,
                },
                cancel,
            )
            .await?;
        res.items
            .pop()
            .ok_or_else(|| EngineError::InvalidResponse("empty batch result".to_owned()))
    }

    /// Translate a phrase into English and generate deduplicated identifier candidates.
    pub async fn translate_for_var_name(
        &self,
        text: &str,
        cancel: CancellationToken,
    ) -> Result<VarNameResponse, EngineError> {
        let (styles, source_lang) = {
            let state = read_unpoisoned(&self.inner.state);
            (
                state.config.edit_assist.var_name_styles.clone(),
                state.config.languages.source.clone(),
            )
        };

        let mut res = self
            .translate_batch(
                BatchTranslateRequest {
                    items: vec![text.to_owned()],
                    source_lang: Some(source_lang),
                    target_lang: Some("en".to_owned()),
                    skip_target_lang: SkipTargetLang::Disabled,
                    mode: TranslateMode::VarName,
                },
                cancel,
            )
            .await?;

        let item = res
            .items
            .pop()
            .ok_or_else(|| EngineError::InvalidResponse("empty var-name result".to_owned()))?;
        let candidates = generate_candidates(&item.text, &styles);

        Ok(VarNameResponse {
            english_phrase: item.text,
            candidates,
            provider_id: item.provider_id,
            from_cache: item.from_cache,
        })
    }

    /// Translate a batch of strings with cache-before-circuit, single-flight dedup,
    /// placeholder protection, and dynamic ordered provider failover.
    pub async fn translate_batch(
        &self,
        req: BatchTranslateRequest,
        cancel: CancellationToken,
    ) -> Result<BatchTranslateResult, EngineError> {
        if cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        if req.items.is_empty() {
            return Ok(BatchTranslateResult {
                items: Vec::new(),
                cache_hits: 0,
                network_translated: 0,
                skipped_count: 0,
            });
        }

        let (source_lang, target_lang, glossary, enabled_slots) = {
            let state = read_unpoisoned(&self.inner.state);
            let src = req
                .source_lang
                .clone()
                .unwrap_or_else(|| state.config.languages.source.clone());
            let tgt = req
                .target_lang
                .clone()
                .unwrap_or_else(|| state.config.languages.target.clone());
            let enabled: Vec<ProviderSlot> = state
                .slots
                .iter()
                .filter(|slot| slot.enabled == ProviderEnabled::Enabled)
                .cloned()
                .collect();
            (src, tgt, state.glossary.clone(), enabled)
        };

        let mut results: Vec<Option<BatchTranslateItem>> = vec![None; req.items.len()];
        // Layer 1: Noise & target-language skip.
        let (unresolved, skipped_count) = filter_skippable(&req, &target_lang, &mut results);

        if unresolved.is_empty() {
            return Ok(BatchTranslateResult {
                items: finalize_items(results, &req.items),
                cache_hits: 0,
                network_translated: 0,
                skipped_count,
            });
        }

        if enabled_slots.is_empty() {
            return Err(EngineError::NoProvidersConfigured);
        }

        // Layer 2: Cache-Before-Circuit with per-provider isolation.
        let (cache_hits, miss_positions) = self
            .lookup_cached_items(
                &enabled_slots,
                unresolved,
                &req.items,
                &source_lang,
                &target_lang,
                glossary.hash(),
                req.mode,
                &mut results,
            )
            .await?;

        if miss_positions.is_empty() {
            return Ok(BatchTranslateResult {
                items: finalize_items(results, &req.items),
                cache_hits,
                network_translated: 0,
                skipped_count,
            });
        }

        let (unique_texts, miss_to_unique) = deduplicate_misses(&miss_positions);
        let ctx = DispatchContext {
            source_lang: &source_lang,
            target_lang: &target_lang,
            glossary: &glossary,
            mode: req.mode,
        };

        // Layer 3-6: Single-flight (for single unique miss) or chunked ordered failover.
        let translated_unique = self
            .translate_misses(&enabled_slots, &unique_texts, &ctx, &cancel)
            .await?;

        let network_translated = miss_positions.len();
        for ((idx, _), u_idx) in miss_positions.into_iter().zip(miss_to_unique) {
            let (text, provider_id) = translated_unique[u_idx].clone();
            results[idx] = Some(BatchTranslateItem {
                text,
                provider_id,
                from_cache: false,
                skipped: false,
            });
        }

        Ok(BatchTranslateResult {
            items: finalize_items(results, &req.items),
            cache_hits,
            network_translated,
            skipped_count,
        })
    }

    async fn translate_misses(
        &self,
        enabled_slots: &[ProviderSlot],
        unique_texts: &[String],
        ctx: &DispatchContext<'_>,
        cancel: &CancellationToken,
    ) -> Result<Vec<(String, String)>, EngineError> {
        if unique_texts.len() == 1 {
            let text = unique_texts[0].clone();
            let flight_key = make_flight_key(
                enabled_slots,
                &text,
                ctx.source_lang,
                ctx.target_lang,
                ctx.glossary.hash(),
                ctx.mode,
            );
            let engine = self.clone();
            let src = ctx.source_lang.to_owned();
            let tgt = ctx.target_lang.to_owned();
            let glos = ctx.glossary.clone();
            let mode = ctx.mode;
            let slots = enabled_slots.to_vec();
            let one = self
                .inner
                .dedup
                .execute(flight_key, cancel, move |upstream_cancel| async move {
                    let owned_ctx = DispatchContext {
                        source_lang: &src,
                        target_lang: &tgt,
                        glossary: &glos,
                        mode,
                    };
                    // `try_provider_chunks` persists each succeeded chunk immediately,
                    // even if all waiters cancel right after the upstream response arrives.
                    let mut out = engine
                        .translate_via_providers(
                            &slots,
                            std::slice::from_ref(&text),
                            &owned_ctx,
                            &upstream_cancel,
                        )
                        .await?;
                    out.pop().ok_or_else(|| {
                        EngineError::InvalidResponse("provider returned empty batch".to_owned())
                    })
                })
                .await?;
            return Ok(vec![one]);
        }

        self.translate_via_providers(enabled_slots, unique_texts, ctx, cancel)
            .await
    }

    /// Probe every enabled provider with a short sample request without affecting production cache.
    pub async fn test_providers(&self, cancel: CancellationToken) -> ProviderTestResponse {
        let (target_lang, slots) = {
            let state = read_unpoisoned(&self.inner.state);
            let enabled: Vec<ProviderSlot> = state
                .slots
                .iter()
                .filter(|slot| slot.enabled == ProviderEnabled::Enabled)
                .cloned()
                .collect();
            (state.config.languages.target.clone(), enabled)
        };

        let mut results = Vec::with_capacity(slots.len());
        let sample = [TEST_PROBE_TEXT.to_owned()];

        for slot in slots {
            let started = Instant::now();
            let Some(provider) = slot.provider.as_ref() else {
                results.push(ProviderTestResult {
                    id: slot.id,
                    ok: false,
                    latency_ms: 0,
                    sample_translation: None,
                    error: slot
                        .init_error
                        .clone()
                        .or_else(|| Some("provider failed to initialize".to_owned())),
                });
                continue;
            };

            let outcome = provider
                .translate_batch(
                    &sample,
                    "en",
                    &target_lang,
                    None,
                    TranslateMode::Standard,
                    cancel.clone(),
                )
                .await;
            let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

            match outcome {
                Ok(mut items) => results.push(ProviderTestResult {
                    id: slot.id,
                    ok: true,
                    latency_ms,
                    sample_translation: items.pop(),
                    error: None,
                }),
                Err(err) => results.push(ProviderTestResult {
                    id: slot.id,
                    ok: false,
                    latency_ms,
                    sample_translation: None,
                    error: Some(err.to_string()),
                }),
            }
        }

        ProviderTestResponse { results }
    }

    async fn translate_via_providers(
        &self,
        enabled_slots: &[ProviderSlot],
        texts: &[String],
        ctx: &DispatchContext<'_>,
        cancel: &CancellationToken,
    ) -> Result<Vec<(String, String)>, EngineError> {
        let mut min_retry_after: Option<u64> = None;
        let mut saw_rate_limit_or_open = false;
        let mut saw_non_rate_limit_err: Option<EngineError> = None;

        for slot in enabled_slots {
            if cancel.is_cancelled() {
                return Err(EngineError::Cancelled);
            }

            let Some(provider) = slot.provider.as_ref() else {
                let err = EngineError::Config(
                    slot.init_error
                        .clone()
                        .unwrap_or_else(|| format!("provider {:?} unavailable", slot.id)),
                );
                saw_non_rate_limit_err = Some(err);
                continue;
            };

            match self
                .try_provider_chunks(slot, provider.as_ref(), texts, ctx, cancel)
                .await
            {
                Ok(items) => {
                    return Ok(items
                        .into_iter()
                        .map(|text| (text, slot.id.clone()))
                        .collect());
                }
                Err(EngineError::Cancelled) => return Err(EngineError::Cancelled),
                Err(err) => {
                    if matches!(
                        err,
                        EngineError::RateLimited429 { .. }
                            | EngineError::CaptchaDetected
                            | EngineError::QuotaForbidden403
                            | EngineError::CircuitOpen { .. }
                    ) {
                        saw_rate_limit_or_open = true;
                        let secs = slot
                            .circuit
                            .retry_after_secs()
                            .or_else(|| err.retry_after().map(|d| d.as_secs().max(1)))
                            .unwrap_or(DEFAULT_COOLDOWN_FALLBACK_SECS);
                        min_retry_after = Some(min_retry_after.map_or(secs, |cur| cur.min(secs)));
                    } else if let Some(secs) = err.retry_after().map(|d| d.as_secs().max(1)) {
                        saw_rate_limit_or_open = true;
                        min_retry_after = Some(min_retry_after.map_or(secs, |cur| cur.min(secs)));
                    } else if saw_non_rate_limit_err.is_none() {
                        saw_non_rate_limit_err = Some(err);
                    }
                }
            }
        }

        if saw_rate_limit_or_open && saw_non_rate_limit_err.is_none() {
            return Err(EngineError::AllProvidersRateLimited {
                next_retry_after_secs: min_retry_after.unwrap_or(DEFAULT_COOLDOWN_FALLBACK_SECS),
            });
        }
        Err(saw_non_rate_limit_err.unwrap_or(EngineError::NoProvidersConfigured))
    }

    async fn try_provider_chunks(
        &self,
        slot: &ProviderSlot,
        provider: &dyn TranslationProvider,
        texts: &[String],
        ctx: &DispatchContext<'_>,
        cancel: &CancellationToken,
    ) -> Result<Vec<String>, EngineError> {
        let style = provider.protection_style();
        let protected_all: Vec<ProtectedText> = texts
            .iter()
            .map(|text| protect(text, style, ctx.glossary))
            .collect();
        let masked_all: Vec<String> = protected_all.iter().map(|p| p.masked.clone()).collect();
        let chunks = chunk_indices(&masked_all, &slot.batch);

        let mut all_restored = Vec::with_capacity(texts.len());
        for chunk in chunks {
            let chunk_restored = self
                .execute_and_cache_chunk(
                    slot,
                    provider,
                    &chunk,
                    texts,
                    &masked_all,
                    &protected_all,
                    ctx,
                    cancel,
                )
                .await?;
            all_restored.extend(chunk_restored);
        }

        Ok(all_restored)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal helper avoids heap-allocating an argument struct on the hot batch path"
    )]
    async fn lookup_cached_items(
        &self,
        enabled_slots: &[ProviderSlot],
        mut unresolved: Vec<usize>,
        items: &[String],
        source_lang: &str,
        target_lang: &str,
        glossary_hash: &str,
        mode: TranslateMode,
        results: &mut [Option<BatchTranslateItem>],
    ) -> Result<(usize, Vec<(usize, String)>), EngineError> {
        // Probe enabled providers in priority order; hits ALWAYS return even when all breakers are Open.
        let mut cache_hits = 0usize;
        for slot in enabled_slots {
            if unresolved.is_empty() {
                break;
            }
            let keys: Vec<StoreKey> = unresolved
                .iter()
                .map(|&idx| {
                    make_store_key(
                        &slot.id,
                        &items[idx],
                        source_lang,
                        target_lang,
                        glossary_hash,
                        mode,
                    )
                })
                .collect();
            let cached = self.inner.store.get_batch(&keys).await?;
            let mut still_missing = Vec::new();
            for (pos, idx) in unresolved.into_iter().enumerate() {
                if let Some(hit) = cached.get(pos).and_then(Clone::clone) {
                    results[idx] = Some(BatchTranslateItem {
                        text: hit,
                        provider_id: slot.id.clone(),
                        from_cache: true,
                        skipped: false,
                    });
                    cache_hits += 1;
                } else {
                    still_missing.push(idx);
                }
            }
            unresolved = still_missing;
        }
        let misses = unresolved
            .into_iter()
            .map(|idx| (idx, items[idx].clone()))
            .collect();
        Ok((cache_hits, misses))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal helper avoids cloning per-chunk slices on the hot translation path"
    )]
    async fn execute_and_cache_chunk(
        &self,
        slot: &ProviderSlot,
        provider: &dyn TranslationProvider,
        chunk: &[usize],
        texts: &[String],
        masked_all: &[String],
        protected_all: &[ProtectedText],
        ctx: &DispatchContext<'_>,
        cancel: &CancellationToken,
    ) -> Result<Vec<String>, EngineError> {
        let permit =
            slot.circuit
                .acquire()
                .map_err(|retry_after_secs| EngineError::CircuitOpen {
                    provider_id: slot.id.clone(),
                    retry_after_secs,
                })?;

        // Keep the circuit permit alive across the rate-limit wait and HTTP request.
        // Dropping on cancellation automatically releases HalfOpen probe_in_flight.
        let _rl_permit = slot.limiter.acquire(cancel).await?;

        let chunk_masked: Vec<String> = chunk.iter().map(|&i| masked_all[i].clone()).collect();
        let chunk_raw_refs: Vec<&str> = chunk.iter().map(|&i| texts[i].as_str()).collect();
        let glossary_prompt = if provider.provider_type() == ProviderType::OpenaiCompatible {
            ctx.glossary.format_prompt_fragment(&chunk_raw_refs)
        } else {
            None
        };

        let outcome = provider
            .translate_batch(
                &chunk_masked,
                ctx.source_lang,
                ctx.target_lang,
                glossary_prompt.as_deref(),
                ctx.mode,
                cancel.clone(),
            )
            .await;

        match outcome {
            Ok(translated_chunk) => {
                if translated_chunk.len() != chunk.len() {
                    let err = EngineError::InvalidResponse(format!(
                        "provider {:?} returned {} items for chunk of {}",
                        slot.id,
                        translated_chunk.len(),
                        chunk.len()
                    ));
                    if let Some(reason) = err.trips_circuit() {
                        let transition = permit.record_failure(
                            &slot.circuit,
                            reason,
                            None,
                            Some(err.to_string()),
                        );
                        if transition != Transition::Unchanged {
                            self.emit_status();
                        }
                    }
                    return Err(err);
                }

                let transition = permit.record_success(&slot.circuit);
                if transition != Transition::Unchanged {
                    self.emit_status();
                }

                Ok(self
                    .restore_and_cache_chunk(
                        slot,
                        chunk,
                        translated_chunk,
                        texts,
                        protected_all,
                        ctx,
                    )
                    .await)
            }
            Err(EngineError::Cancelled) => {
                drop(permit);
                Err(EngineError::Cancelled)
            }
            Err(err) => {
                if let Some(reason) = err.trips_circuit() {
                    let transition = permit.record_failure(
                        &slot.circuit,
                        reason,
                        err.retry_after(),
                        Some(err.to_string()),
                    );
                    if transition != Transition::Unchanged {
                        self.emit_status();
                    }
                }
                Err(err)
            }
        }
    }

    async fn restore_and_cache_chunk(
        &self,
        slot: &ProviderSlot,
        chunk: &[usize],
        translated_chunk: Vec<String>,
        texts: &[String],
        protected_all: &[ProtectedText],
        ctx: &DispatchContext<'_>,
    ) -> Vec<String> {
        let mut chunk_restored = Vec::with_capacity(chunk.len());
        let mut chunk_entries = Vec::with_capacity(chunk.len());
        for (&idx, raw_translated) in chunk.iter().zip(translated_chunk) {
            let restored = restore(&protected_all[idx], &raw_translated);
            if !restored.missing_tokens.is_empty() {
                tracing::debug!(
                    provider = %slot.id,
                    missing = ?restored.missing_tokens,
                    "some protected tokens were missing in provider output"
                );
            }
            chunk_entries.push(StoreEntry {
                key: make_store_key(
                    &slot.id,
                    &texts[idx],
                    ctx.source_lang,
                    ctx.target_lang,
                    ctx.glossary.hash(),
                    ctx.mode,
                ),
                translation: restored.text.clone(),
                provider_id: slot.id.clone(),
            });
            chunk_restored.push(restored.text);
        }
        // Persist each completed chunk immediately so a later chunk hitting 429
        // never discards earlier successful translations.
        if let Err(err) = self.inner.store.put_batch(&chunk_entries).await {
            tracing::warn!(
                provider = %slot.id,
                error = %err,
                "failed to persist translated chunk to cache"
            );
        }
        chunk_restored
    }

    fn emit_status(&self) {
        let notification = self.status_snapshot();
        let _ = self.inner.status_tx.send(notification);
    }
}

fn build_slots(
    config: &RuntimeConfig,
    existing: &HashMap<String, ProviderSlot>,
    clock: &Arc<dyn Clock>,
) -> (Vec<ProviderSlot>, Vec<String>) {
    let mut slots = Vec::with_capacity(config.providers.len());
    let mut reset_ids = Vec::new();

    for prov_cfg in &config.providers {
        let fingerprint = provider_config_fingerprint(prov_cfg, &config.network);
        let prev = existing.get(&prov_cfg.id);
        let unchanged = prev.is_some_and(|slot| slot.fingerprint == fingerprint);

        let (provider, init_error, batch, limiter) = build_provider_runtime(prov_cfg, config);
        let circuit = if let Some(prev_slot) = prev
            && unchanged
        {
            prev_slot
                .circuit
                .update_config(config.circuit_breaker.clone());
            prev_slot.circuit.clone()
        } else {
            if prev.is_some() {
                reset_ids.push(prov_cfg.id.clone());
            }
            CircuitBreaker::with_clock(config.circuit_breaker.clone(), Arc::clone(clock))
        };

        slots.push(ProviderSlot {
            id: prov_cfg.id.clone(),
            provider_type: prov_cfg.r#type,
            enabled: ProviderEnabled::from(prov_cfg.enabled),
            fingerprint,
            provider,
            init_error,
            batch,
            circuit,
            limiter,
        });
    }

    (slots, reset_ids)
}

fn build_provider_runtime(
    prov_cfg: &ProviderConfig,
    config: &RuntimeConfig,
) -> (
    Option<Arc<dyn TranslationProvider>>,
    Option<String>,
    BatchConfig,
    RateLimiter,
) {
    match build_provider(prov_cfg, &config.network) {
        Ok(provider) => {
            let batch = prov_cfg
                .batch
                .clone()
                .unwrap_or_else(|| provider.default_batch());
            let rl_cfg = prov_cfg
                .rate_limit
                .clone()
                .unwrap_or_else(|| provider.default_rate_limit());
            (Some(provider), None, batch, RateLimiter::new(&rl_cfg))
        }
        Err(err) => {
            let batch = prov_cfg.batch.clone().unwrap_or_default();
            let rl_cfg = prov_cfg.rate_limit.clone().unwrap_or_default();
            (
                None,
                Some(err.to_string()),
                batch,
                RateLimiter::new(&rl_cfg),
            )
        }
    }
}

fn make_store_key(
    provider_id: &str,
    text: &str,
    source_lang: &str,
    target_lang: &str,
    glossary_hash: &str,
    mode: TranslateMode,
) -> StoreKey {
    let mode_tag = match mode {
        TranslateMode::Standard => glossary_hash.to_owned(),
        TranslateMode::VarName => format!("{glossary_hash}:varname"),
    };
    StoreKey {
        provider_id: provider_id.to_owned(),
        text: text.to_owned(),
        source_lang: source_lang.to_owned(),
        target_lang: target_lang.to_owned(),
        glossary_hash: mode_tag,
    }
}

fn make_flight_key(
    enabled_slots: &[ProviderSlot],
    text: &str,
    source_lang: &str,
    target_lang: &str,
    glossary_hash: &str,
    mode: TranslateMode,
) -> String {
    let mut hasher = blake3::Hasher::new();
    for slot in enabled_slots {
        hasher.update(slot.id.as_bytes());
        hasher.update(b",");
    }
    hasher.update(b"\0");
    hasher.update(source_lang.as_bytes());
    hasher.update(b"\0");
    hasher.update(target_lang.as_bytes());
    hasher.update(b"\0");
    hasher.update(glossary_hash.as_bytes());
    if mode == TranslateMode::VarName {
        hasher.update(b":varname");
    }
    hasher.update(b"\0");
    hasher.update(text.as_bytes());
    hasher.finalize().to_hex().to_string()
}

fn chunk_indices(items: &[String], batch: &BatchConfig) -> Vec<Vec<usize>> {
    let max_items = batch.max_items.max(1);
    let max_chars = batch.max_chars.max(1);
    let mut chunks = Vec::new();
    let mut current = Vec::new();
    let mut current_chars = 0usize;

    for (idx, item) in items.iter().enumerate() {
        let len = item.chars().count();
        if !current.is_empty() && (current.len() >= max_items || current_chars + len > max_chars) {
            chunks.push(std::mem::take(&mut current));
            current_chars = 0;
        }
        current.push(idx);
        current_chars += len;
    }

    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

fn build_status_notification(providers: Vec<ProviderStatus>) -> StatusNotification {
    let enabled: Vec<&ProviderStatus> = providers.iter().filter(|p| p.enabled).collect();
    let all_cooling = !enabled.is_empty()
        && enabled.iter().all(|p| {
            p.state == CircuitBreakerStateKind::Open && p.retry_after_secs.is_some_and(|s| s > 0)
        });
    let next_retry_after_secs = if all_cooling {
        enabled.iter().filter_map(|p| p.retry_after_secs).min()
    } else {
        None
    };
    let active_provider_id = enabled
        .iter()
        .find(|p| p.state != CircuitBreakerStateKind::Open)
        .map(|p| p.id.clone());

    let summary = if enabled.is_empty() {
        Some("No enabled translation providers".to_owned())
    } else if all_cooling {
        let secs = next_retry_after_secs.unwrap_or(DEFAULT_COOLDOWN_FALLBACK_SECS);
        Some(format!("All providers cooling down ({secs}s)"))
    } else {
        active_provider_id
            .as_ref()
            .map(|id| format!("Active provider: {id}"))
    };

    StatusNotification {
        providers,
        all_cooling,
        next_retry_after_secs,
        active_provider_id,
        summary,
    }
}

fn finalize_items(
    results: Vec<Option<BatchTranslateItem>>,
    originals: &[String],
) -> Vec<BatchTranslateItem> {
    results
        .into_iter()
        .zip(originals.iter())
        .map(|(opt, orig)| {
            opt.unwrap_or_else(|| BatchTranslateItem {
                text: orig.clone(),
                provider_id: "skip".to_owned(),
                from_cache: false,
                skipped: true,
            })
        })
        .collect()
}

fn filter_skippable(
    req: &BatchTranslateRequest,
    target_lang: &str,
    results: &mut [Option<BatchTranslateItem>],
) -> (Vec<usize>, usize) {
    let mut unresolved = Vec::new();
    let mut skipped_count = 0usize;

    for (idx, text) in req.items.iter().enumerate() {
        if is_noise_text(text)
            || (req.skip_target_lang == SkipTargetLang::Enabled
                && is_target_language(text, target_lang))
        {
            results[idx] = Some(BatchTranslateItem {
                text: text.clone(),
                provider_id: "skip".to_owned(),
                from_cache: false,
                skipped: true,
            });
            skipped_count += 1;
        } else {
            unresolved.push(idx);
        }
    }

    (unresolved, skipped_count)
}

fn deduplicate_misses(miss_positions: &[(usize, String)]) -> (Vec<String>, Vec<usize>) {
    let mut unique_texts: Vec<String> = Vec::new();
    let mut text_to_unique: HashMap<String, usize> = HashMap::new();
    let mut miss_to_unique: Vec<usize> = Vec::with_capacity(miss_positions.len());
    for (_, text) in miss_positions {
        let u_idx = if let Some(&existing) = text_to_unique.get(text) {
            existing
        } else {
            let next = unique_texts.len();
            text_to_unique.insert(text.clone(), next);
            unique_texts.push(text.clone());
            next
        };
        miss_to_unique.push(u_idx);
    }
    (unique_texts, miss_to_unique)
}

fn read_unpoisoned<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn write_unpoisoned<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
