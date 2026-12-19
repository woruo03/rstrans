//! JSON-RPC 2.0 request and notification dispatcher for `rstrans-daemon`.

use std::collections::HashMap;
use std::sync::Arc;

use dashmap::mapref::entry::Entry;
use rstrans_cache::HistoryRecord;
use rstrans_engine::error::EngineError;
use rstrans_engine::glossary::Glossary;
use rstrans_engine::lang::{
    detect_language, is_noise_text, is_target_language, resolve_bidirectional_target,
};
use rstrans_engine::pipeline::{BatchTranslateRequest, SkipTargetLang};
use rstrans_engine::providers::TranslateMode;
use rstrans_extract::{
    CommentBlock, DocumentSnapshot, ExtractError, MergeLineComments, clean_lsp_markdown,
    format_comment_replacement, format_string_replacement_for_language, is_meaningful_string,
    reflow_translation,
};
use rstrans_markdown::{build_render_response, collect_translatable_items, parse_markdown};
use rstrans_protocol::config::{HoverDisplayMode, RuntimeConfig};
use rstrans_protocol::error::{
    ALL_PROVIDERS_RATE_LIMITED, DOCUMENT_NOT_SYNCED, INTERNAL_ERROR, INVALID_CONFIG,
    INVALID_PARAMS, METHOD_NOT_FOUND, PROVIDER_ERROR, REQUEST_CANCELLED,
};
use rstrans_protocol::rpc::{
    CancelParams, RequestId, RpcError, RpcNotification, RpcRequest, RpcResponse, methods,
};
use rstrans_protocol::types::{
    ConfigUpdateParams, ConfigUpdateResponse, DocCloseParams, DocSyncParams, HistoryListRequest,
    HistoryListResponse, HoverRequest, HoverResponse, HoverTargetKind, MarkdownRenderRequest,
    PingResponse, Range, RenderedComment, ReplaceRequest, ReplaceResponse, TextTranslateRequest,
    TextTranslateResponse, VarNameRequest, ViewportRequest, ViewportResponse,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::glossary_loader::merge_workspace_glossaries;
use crate::state::{DaemonState, DocCommand, TrackedRequest};
use crate::store_adapter::to_cache_key;

/// Handle a fire-and-forget JSON-RPC notification synchronously on the reader loop
/// without blocking on tree-sitter parsing or disk I/O.
pub(crate) fn handle_notification(state: &Arc<DaemonState>, notif: RpcNotification) {
    match notif.method.as_str() {
        methods::DOC_SYNC => match parse_params::<DocSyncParams>(notif.params) {
            Ok(params) => {
                let cfg = state.config_snapshot();
                let extract_cfg = &cfg.extract;
                let merge_mode = if extract_cfg.merge_adjacent_line_comments {
                    MergeLineComments::Enabled
                } else {
                    MergeLineComments::Disabled
                };
                if let Err(err) = state.doc_tx.try_send(DocCommand::Sync {
                    params,
                    max_file_size_bytes: extract_cfg.max_file_size_bytes,
                    merge_mode,
                }) {
                    tracing::warn!(error = %err, "failed to enqueue doc/sync");
                }
            }
            Err(err) => {
                tracing::warn!(error = %err.message, "invalid doc/sync params");
            }
        },
        methods::DOC_CLOSE => match parse_params::<DocCloseParams>(notif.params) {
            Ok(params) => {
                if let Err(err) = state.doc_tx.try_send(DocCommand::Close { uri: params.uri }) {
                    tracing::warn!(error = %err, "failed to enqueue doc/close");
                }
            }
            Err(err) => {
                tracing::warn!(error = %err.message, "invalid doc/close params");
            }
        },
        methods::CANCEL_REQUEST => match parse_params::<CancelParams>(notif.params) {
            Ok(params) => {
                if let Some((_, tracked)) = state.in_flight.remove(&params.id) {
                    tracked.token.cancel();
                    tracing::debug!(id = %params.id, "cancelled in-flight request");
                }
            }
            Err(err) => {
                tracing::warn!(error = %err.message, "invalid $/cancelRequest params");
            }
        },
        other => {
            tracing::debug!(method = other, "ignoring unknown notification");
        }
    }
}

/// Dispatch an incoming JSON-RPC request and return its response envelope.
pub(crate) async fn handle_request(
    state: Arc<DaemonState>,
    req: RpcRequest,
    cancel: CancellationToken,
) -> (RpcResponse, bool) {
    let id = req.id.clone();
    let is_shutdown = req.method == methods::SYSTEM_SHUTDOWN;

    let result = match req.method.as_str() {
        methods::SYSTEM_PING => {
            let payload = PingResponse {
                version: env!("CARGO_PKG_VERSION").to_owned(),
                uptime_secs: state.started_at.elapsed().as_secs(),
            };
            to_value(payload)
        }
        methods::SYSTEM_SHUTDOWN => Ok(json!({})),
        methods::CONFIG_UPDATE => handle_config_update(&state, req.params).await,
        methods::TRANSLATE_HOVER => handle_hover(&state, req.params, cancel).await,
        methods::TRANSLATE_VIEWPORT => handle_viewport(&state, req.params, cancel).await,
        methods::TRANSLATE_REPLACE => handle_replace(&state, req.params, cancel).await,
        methods::TRANSLATE_VAR_NAME => handle_var_name(&state, req.params, cancel).await,
        methods::TRANSLATE_TEXT => handle_text(&state, req.params, cancel).await,
        methods::MARKDOWN_RENDER => handle_markdown_render(&state, req.params, cancel).await,
        methods::CACHE_STATS => handle_cache_stats(&state).await,
        methods::CACHE_CLEAR => handle_cache_clear(&state).await,
        methods::HISTORY_LIST => handle_history_list(&state, req.params).await,
        methods::HISTORY_CLEAR => handle_history_clear(&state).await,
        methods::PROVIDER_STATUS => to_value(state.engine.status_snapshot()),
        methods::PROVIDER_RESET_BREAKERS => {
            state.engine.reset_all_breakers();
            let snapshot = state.engine.status_snapshot();
            state.emit_status(&snapshot);
            to_value(snapshot)
        }
        methods::PROVIDER_TEST => state
            .engine
            .test_providers(cancel)
            .await
            .map_err(map_engine_error)
            .and_then(to_value),
        other => Err(RpcError::new(
            METHOD_NOT_FOUND,
            format!("method not found: {other}"),
        )),
    };

    let response = match result {
        Ok(value) => RpcResponse::ok(id, value),
        Err(err) => RpcResponse::error_for(id, err),
    };
    (response, is_shutdown)
}

async fn handle_config_update(state: &DaemonState, params: Value) -> Result<Value, RpcError> {
    let _config_guard = state.config_lock.lock().await;
    let parsed: ConfigUpdateParams = parse_params(params)?;
    let mut effective_cfg = parsed.config;
    effective_cfg
        .validate()
        .map_err(|err| RpcError::new(INVALID_CONFIG, err.to_string()))?;

    let base_glossary = effective_cfg.glossary.clone();
    let workspace_roots = parsed.workspace_roots;
    let merged_glossary = tokio::task::spawn_blocking(move || {
        merge_workspace_glossaries(&base_glossary, &workspace_roots)
    })
    .await
    .map_err(|err| RpcError::new(INTERNAL_ERROR, format!("glossary loader failed: {err}")))?;
    effective_cfg.glossary = merged_glossary;

    let active_providers: Vec<String> = effective_cfg
        .providers
        .iter()
        .filter(|p| p.enabled)
        .map(|p| p.id.clone())
        .collect();

    let prev_cfg = state.config_snapshot();
    let reset_breakers = state
        .engine
        .update_config(effective_cfg.clone())
        .map_err(map_engine_error)?;

    if let Err(err) = state.cache.update_config(effective_cfg.cache.clone()).await {
        // Roll back engine config so cache and engine remain consistent.
        if let Err(rollback_err) = state.engine.update_config((*prev_cfg).clone()) {
            tracing::error!(error = %rollback_err, "failed to roll back engine config");
        }
        return Err(RpcError::new(
            INTERNAL_ERROR,
            format!("cache config update failed: {err}"),
        ));
    }

    let prev_merge = prev_cfg.extract.merge_adjacent_line_comments;
    let next_merge = effective_cfg.extract.merge_adjacent_line_comments;
    state.log_controller.set_level(effective_cfg.logging.level);
    state.set_config(effective_cfg);

    if prev_merge != next_merge {
        let mode = if next_merge {
            MergeLineComments::Enabled
        } else {
            MergeLineComments::Disabled
        };
        state.reextract_all_ordered(mode).await;
    }

    to_value(ConfigUpdateResponse {
        active_providers,
        reset_breakers,
    })
}

async fn handle_hover(
    state: &DaemonState,
    params: Value,
    cancel: CancellationToken,
) -> Result<Value, RpcError> {
    let req: HoverRequest = parse_params(params)?;
    let cfg = state.config_snapshot();
    state.flush_doc_queue().await;
    let doc = state.docs.get_snapshot(&req.uri).ok();

    if let Some(doc) = doc.as_ref() {
        check_doc_version(doc, req.version)?;

        // Priority 1: Non-empty explicit selection within the synced document.
        if let Some(sel) = req.selection
            && sel.start != sel.end
            && let Ok(selected) = doc.slice_range(sel)
            && !selected.trim().is_empty()
        {
            return hover_for_selection(state, &cfg, sel, selected, cancel).await;
        }

        // Priority 2: Comment block at cursor.
        if cfg.hover.translate_comments
            && let Some(block) = doc.comment_at(req.position)
        {
            return hover_for_comment(state, &cfg, block, cancel).await;
        }

        // Priority 3: Meaningful string literal at cursor.
        if cfg.hover.translate_strings
            && let Some(span) = doc.string_at(req.position)
        {
            let trivial =
                cfg.extract.filter_trivial_strings && !is_meaningful_string(&span.raw_text);
            if !trivial && !is_noise_text(&span.content) {
                return hover_for_string(
                    state,
                    &cfg,
                    span.range,
                    &span.raw_text,
                    &span.content,
                    doc.language_id(),
                    cancel,
                )
                .await;
            }
        }
    }

    // Priority 4: LSP hover prose and/or diagnostics (works even for unsynced >2MB files).
    let lsp_prose = if cfg.hover.translate_lsp {
        req.lsp_markdown
            .as_deref()
            .map(clean_lsp_markdown)
            .filter(|p| !p.trim().is_empty() && !is_noise_text(p))
    } else {
        None
    };

    let diag_prose = if cfg.hover.translate_diagnostics && !req.diagnostics.is_empty() {
        let joined = req
            .diagnostics
            .iter()
            .map(|d| d.trim())
            .filter(|d| !d.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        (!joined.is_empty() && !is_noise_text(&joined)).then_some(joined)
    } else {
        None
    };

    match (lsp_prose, diag_prose) {
        (Some(lsp), Some(diag)) => {
            return hover_for_lsp_and_diagnostics(state, &cfg, lsp, diag, cancel).await;
        }
        (Some(lsp), None) => {
            return hover_for_prose(
                state,
                &cfg,
                HoverTargetKind::Lsp,
                lsp,
                HoverDisplayMode::AppendBelow,
                cancel,
            )
            .await;
        }
        (None, Some(diag)) => {
            return hover_for_prose(
                state,
                &cfg,
                HoverTargetKind::Diagnostic,
                diag,
                HoverDisplayMode::AppendBelow,
                cancel,
            )
            .await;
        }
        (None, None) => {}
    }

    to_value(HoverResponse {
        target_kind: HoverTargetKind::Comment,
        range: None,
        original_text: String::new(),
        translated_text: String::new(),
        display_mode: cfg.hover.content_mode,
        provider_id: "skip".to_owned(),
        from_cache: false,
        replacement_text: None,
        skipped: true,
    })
}

async fn hover_for_selection(
    state: &DaemonState,
    cfg: &RuntimeConfig,
    range: Range,
    original_text: String,
    cancel: CancellationToken,
) -> Result<Value, RpcError> {
    let target_lang = if cfg.edit_assist.bidirectional_replace {
        resolve_bidirectional_target(
            &original_text,
            &cfg.languages.target,
            &cfg.languages.secondary,
        )
    } else {
        cfg.languages.target.clone()
    };

    let skip_flag = if cfg.edit_assist.bidirectional_replace {
        SkipTargetLang::Disabled
    } else {
        SkipTargetLang::from(cfg.languages.skip_if_target_lang)
    };

    let item = state
        .engine
        .translate_single(
            &original_text,
            Some(cfg.languages.source.as_str()),
            Some(target_lang.as_str()),
            skip_flag,
            cancel,
        )
        .await
        .map_err(map_engine_error)?;

    let replacement_text = (!item.skipped).then(|| item.text.clone());
    to_value(HoverResponse {
        target_kind: HoverTargetKind::Selection,
        range: Some(range),
        original_text,
        translated_text: item.text,
        display_mode: cfg.hover.content_mode,
        provider_id: item.provider_id,
        from_cache: item.from_cache,
        replacement_text,
        skipped: item.skipped,
    })
}

async fn hover_for_comment(
    state: &DaemonState,
    cfg: &RuntimeConfig,
    block: CommentBlock,
    cancel: CancellationToken,
) -> Result<Value, RpcError> {
    if cfg.languages.skip_if_target_lang
        && is_target_language(&block.clean_text, &cfg.languages.target)
    {
        return to_value(HoverResponse {
            target_kind: HoverTargetKind::Comment,
            range: Some(block.range),
            original_text: block.clean_text.clone(),
            translated_text: block.clean_text,
            display_mode: cfg.hover.content_mode,
            provider_id: "skip".to_owned(),
            from_cache: false,
            replacement_text: None,
            skipped: true,
        });
    }

    let item = state
        .engine
        .translate_single(
            &block.clean_text,
            Some(cfg.languages.source.as_str()),
            Some(cfg.languages.target.as_str()),
            SkipTargetLang::from(cfg.languages.skip_if_target_lang),
            cancel,
        )
        .await
        .map_err(map_engine_error)?;

    let replacement_text = (!item.skipped).then(|| {
        if cfg.edit_assist.preserve_comment_prefix {
            format_comment_replacement(&block, &item.text)
        } else {
            item.text.clone()
        }
    });

    to_value(HoverResponse {
        target_kind: HoverTargetKind::Comment,
        range: Some(block.range),
        original_text: block.clean_text,
        translated_text: item.text,
        display_mode: cfg.hover.content_mode,
        provider_id: item.provider_id,
        from_cache: item.from_cache,
        replacement_text,
        skipped: item.skipped,
    })
}

async fn hover_for_string(
    state: &DaemonState,
    cfg: &RuntimeConfig,
    range: Range,
    raw_text: &str,
    content: &str,
    language_id: &str,
    cancel: CancellationToken,
) -> Result<Value, RpcError> {
    if cfg.languages.skip_if_target_lang && is_target_language(content, &cfg.languages.target) {
        return to_value(HoverResponse {
            target_kind: HoverTargetKind::StringLiteral,
            range: Some(range),
            original_text: content.to_owned(),
            translated_text: content.to_owned(),
            display_mode: cfg.hover.content_mode,
            provider_id: "skip".to_owned(),
            from_cache: false,
            replacement_text: None,
            skipped: true,
        });
    }

    let item = state
        .engine
        .translate_single(
            content,
            Some(cfg.languages.source.as_str()),
            Some(cfg.languages.target.as_str()),
            SkipTargetLang::from(cfg.languages.skip_if_target_lang),
            cancel,
        )
        .await
        .map_err(map_engine_error)?;

    let replacement_text = (!item.skipped)
        .then(|| format_string_replacement_for_language(raw_text, &item.text, language_id));
    to_value(HoverResponse {
        target_kind: HoverTargetKind::StringLiteral,
        range: Some(range),
        original_text: content.to_owned(),
        translated_text: item.text,
        display_mode: cfg.hover.content_mode,
        provider_id: item.provider_id,
        from_cache: item.from_cache,
        replacement_text,
        skipped: item.skipped,
    })
}

fn diagnostics_header(target_lang: &str) -> &'static str {
    if target_lang
        .get(..2)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("zh"))
    {
        "**诊断:**"
    } else {
        "**Diagnostics:**"
    }
}

async fn hover_for_lsp_and_diagnostics(
    state: &DaemonState,
    cfg: &RuntimeConfig,
    lsp_prose: String,
    diag_prose: String,
    cancel: CancellationToken,
) -> Result<Value, RpcError> {
    let batch_res = state
        .engine
        .translate_batch(
            BatchTranslateRequest {
                items: vec![lsp_prose.clone(), diag_prose.clone()],
                source_lang: Some(cfg.languages.source.clone()),
                target_lang: Some(cfg.languages.target.clone()),
                skip_target_lang: SkipTargetLang::from(cfg.languages.skip_if_target_lang),
                mode: TranslateMode::Standard,
            },
            cancel,
        )
        .await
        .map_err(map_engine_error)?;

    let mut iter = batch_res.items.into_iter();
    let lsp_item = iter.next();
    let diag_item = iter.next();

    let lsp_skipped = lsp_item.as_ref().is_none_or(|i| i.skipped);
    let diag_skipped = diag_item.as_ref().is_none_or(|i| i.skipped);
    let skipped = lsp_skipped && diag_skipped;
    let target_kind = if lsp_skipped && !diag_skipped {
        HoverTargetKind::Diagnostic
    } else {
        HoverTargetKind::Lsp
    };
    let header = diagnostics_header(&cfg.languages.target);

    let translated_text = match (lsp_item.as_ref(), diag_item.as_ref()) {
        (Some(l), Some(d)) if !l.skipped && !d.skipped => {
            format!("{}\n\n---\n{header}\n{}", l.text, d.text)
        }
        (Some(l), _) if !l.skipped => l.text.clone(),
        (_, Some(d)) if !d.skipped => format!("{header}\n{}", d.text),
        _ => lsp_prose.clone(),
    };

    let provider_id = lsp_item
        .as_ref()
        .filter(|i| !i.skipped)
        .or_else(|| diag_item.as_ref().filter(|i| !i.skipped))
        .map_or_else(|| "skip".to_owned(), |i| i.provider_id.clone());
    let from_cache = lsp_item.as_ref().is_some_and(|i| i.from_cache)
        || diag_item.as_ref().is_some_and(|i| i.from_cache);

    to_value(HoverResponse {
        target_kind,
        range: None,
        original_text: format!("{lsp_prose}\n\n{diag_prose}"),
        translated_text,
        display_mode: HoverDisplayMode::AppendBelow,
        provider_id,
        from_cache,
        replacement_text: None,
        skipped,
    })
}

async fn hover_for_prose(
    state: &DaemonState,
    cfg: &RuntimeConfig,
    target_kind: HoverTargetKind,
    prose: String,
    display_mode: HoverDisplayMode,
    cancel: CancellationToken,
) -> Result<Value, RpcError> {
    let item = state
        .engine
        .translate_single(
            &prose,
            Some(cfg.languages.source.as_str()),
            Some(cfg.languages.target.as_str()),
            SkipTargetLang::from(cfg.languages.skip_if_target_lang),
            cancel,
        )
        .await
        .map_err(map_engine_error)?;

    to_value(HoverResponse {
        target_kind,
        range: None,
        original_text: prose,
        translated_text: item.text,
        display_mode,
        provider_id: item.provider_id,
        from_cache: item.from_cache,
        replacement_text: None,
        skipped: item.skipped,
    })
}

async fn handle_viewport(
    state: &DaemonState,
    params: Value,
    cancel: CancellationToken,
) -> Result<Value, RpcError> {
    let req: ViewportRequest = parse_params(params)?;
    let cfg = state.config_snapshot();
    let buffer_lines = req.buffer_lines.unwrap_or(cfg.browse.viewport_buffer_lines);
    let max_line_width = req.max_line_width.unwrap_or(cfg.browse.max_line_width);

    state.flush_doc_queue().await;
    let doc = state
        .docs
        .get_snapshot(&req.uri)
        .map_err(map_extract_error)?;
    check_doc_version(&doc, req.version)?;
    let blocks = doc.comments_in_ranges(&req.visible_ranges, buffer_lines);

    let mut skipped_target_lang: usize = 0;
    let mut candidate_blocks: Vec<CommentBlock> = Vec::with_capacity(blocks.len());
    for block in blocks {
        if is_noise_text(&block.clean_text) {
            continue;
        }
        if cfg.languages.skip_if_target_lang
            && is_target_language(&block.clean_text, &cfg.languages.target)
        {
            skipped_target_lang = skipped_target_lang.saturating_add(1);
            continue;
        }
        candidate_blocks.push(block);
    }

    if candidate_blocks.is_empty() {
        return to_value(ViewportResponse {
            comments: Vec::new(),
            skipped_target_lang,
            cache_hits: 0,
            network_translated: 0,
            all_providers_cooling: false,
            next_retry_after_secs: None,
        });
    }

    let texts: Vec<String> = candidate_blocks
        .iter()
        .map(|b| b.clean_text.clone())
        .collect();

    let batch_req = BatchTranslateRequest {
        items: texts,
        source_lang: Some(cfg.languages.source.clone()),
        target_lang: Some(cfg.languages.target.clone()),
        skip_target_lang: SkipTargetLang::from(cfg.languages.skip_if_target_lang),
        mode: TranslateMode::Standard,
    };

    match state.engine.translate_batch(batch_req, cancel).await {
        Ok(res) => {
            let mut comments = Vec::with_capacity(candidate_blocks.len());
            for (block, item) in candidate_blocks.into_iter().zip(res.items) {
                if item.skipped {
                    continue;
                }
                let lines = reflow_translation(&block, &item.text, max_line_width);
                comments.push(RenderedComment {
                    block_range: block.range,
                    lines,
                    full_translation: item.text,
                    provider_id: item.provider_id,
                    from_cache: item.from_cache,
                });
            }
            to_value(ViewportResponse {
                comments,
                skipped_target_lang,
                cache_hits: res.cache_hits,
                network_translated: res.network_translated,
                all_providers_cooling: false,
                next_retry_after_secs: None,
            })
        }
        Err(EngineError::AllProvidersRateLimited {
            next_retry_after_secs,
        }) => {
            let (comments, cache_hits) =
                load_cached_viewport_comments(state, &cfg, candidate_blocks, max_line_width).await;
            to_value(ViewportResponse {
                comments,
                skipped_target_lang,
                cache_hits,
                network_translated: 0,
                all_providers_cooling: true,
                next_retry_after_secs: Some(next_retry_after_secs),
            })
        }
        Err(err) => Err(map_engine_error(err)),
    }
}

async fn load_cached_viewport_comments(
    state: &DaemonState,
    cfg: &RuntimeConfig,
    blocks: Vec<CommentBlock>,
    max_line_width: usize,
) -> (Vec<RenderedComment>, usize) {
    let glossary = Glossary::from_config(&cfg.glossary);
    let enabled_ids: Vec<&str> = cfg
        .providers
        .iter()
        .filter(|p| p.enabled)
        .map(|p| p.id.as_str())
        .collect();
    if enabled_ids.is_empty() || blocks.is_empty() {
        return (Vec::new(), 0);
    }

    let mut resolved: Vec<Option<(String, String)>> = vec![None; blocks.len()];
    let mut unresolved: Vec<usize> = (0..blocks.len()).collect();

    for provider_id in enabled_ids {
        if unresolved.is_empty() {
            break;
        }
        let cache_keys: Vec<rstrans_cache::CacheKey> = unresolved
            .iter()
            .map(|&idx| {
                let key = state.engine.build_store_key(
                    provider_id,
                    &blocks[idx].clean_text,
                    &cfg.languages.source,
                    &cfg.languages.target,
                    glossary.hash(),
                    TranslateMode::Standard,
                );
                to_cache_key(&key)
            })
            .collect();

        let Ok(cached) = state.cache.get_batch(&cache_keys).await else {
            break;
        };

        let mut still_missing = Vec::new();
        for (idx, hit) in unresolved.into_iter().zip(cached) {
            if let Some(translated) = hit {
                resolved[idx] = Some((translated, provider_id.to_owned()));
            } else {
                still_missing.push(idx);
            }
        }
        unresolved = still_missing;
    }

    let mut comments = Vec::new();
    let mut cache_hits: usize = 0;
    for (block, entry) in blocks.into_iter().zip(resolved) {
        if let Some((translated, provider_id)) = entry {
            cache_hits = cache_hits.saturating_add(1);
            let lines = reflow_translation(&block, &translated, max_line_width);
            comments.push(RenderedComment {
                block_range: block.range,
                lines,
                full_translation: translated,
                provider_id,
                from_cache: true,
            });
        }
    }
    (comments, cache_hits)
}

async fn handle_replace(
    state: &DaemonState,
    params: Value,
    cancel: CancellationToken,
) -> Result<Value, RpcError> {
    let req: ReplaceRequest = parse_params(params)?;
    let cfg = state.config_snapshot();
    state.flush_doc_queue().await;
    let doc = state
        .docs
        .get_snapshot(&req.uri)
        .map_err(map_extract_error)?;
    check_doc_version(&doc, req.version)?;

    let target = resolve_replace_target(&doc, &req)?;
    let target_lang = if cfg.edit_assist.bidirectional_replace {
        resolve_bidirectional_target(
            &target.source_text,
            &cfg.languages.target,
            &cfg.languages.secondary,
        )
    } else {
        cfg.languages.target.clone()
    };

    let item = state
        .engine
        .translate_single(
            &target.source_text,
            Some(cfg.languages.source.as_str()),
            Some(target_lang.as_str()),
            SkipTargetLang::Disabled,
            cancel,
        )
        .await
        .map_err(map_engine_error)?;

    let replacement_text = match target.kind {
        ReplaceTargetKind::Selection => item.text.clone(),
        ReplaceTargetKind::Comment(block) => {
            if cfg.edit_assist.preserve_comment_prefix {
                format_comment_replacement(&block, &item.text)
            } else {
                item.text.clone()
            }
        }
        ReplaceTargetKind::StringLiteral { raw_text } => {
            format_string_replacement_for_language(&raw_text, &item.text, doc.language_id())
        }
    };

    to_value(ReplaceResponse {
        range: target.range,
        original_text: target.source_text,
        translated_text: item.text,
        replacement_text,
        target_lang,
        provider_id: item.provider_id,
        from_cache: item.from_cache,
    })
}

enum ReplaceTargetKind {
    Selection,
    Comment(CommentBlock),
    StringLiteral { raw_text: String },
}

struct ReplaceTarget {
    range: Range,
    source_text: String,
    kind: ReplaceTargetKind,
}

fn resolve_replace_target(
    doc: &DocumentSnapshot,
    req: &ReplaceRequest,
) -> Result<ReplaceTarget, RpcError> {
    if let Some(sel) = req.selection
        && sel.start != sel.end
    {
        let text = doc.slice_range(sel).map_err(map_extract_error)?;
        if !text.trim().is_empty() {
            return Ok(ReplaceTarget {
                range: sel,
                source_text: text,
                kind: ReplaceTargetKind::Selection,
            });
        }
    }

    if let Some(block) = doc.comment_at(req.position) {
        return Ok(ReplaceTarget {
            range: block.range,
            source_text: block.clean_text.clone(),
            kind: ReplaceTargetKind::Comment(block),
        });
    }

    if let Some(span) = doc.string_at(req.position) {
        return Ok(ReplaceTarget {
            range: span.range,
            source_text: span.content,
            kind: ReplaceTargetKind::StringLiteral {
                raw_text: span.raw_text,
            },
        });
    }

    Err(RpcError::new(
        INVALID_PARAMS,
        "no selection, comment, or string literal found at position",
    ))
}

async fn handle_var_name(
    state: &DaemonState,
    params: Value,
    cancel: CancellationToken,
) -> Result<Value, RpcError> {
    let req: VarNameRequest = parse_params(params)?;
    let res = state
        .engine
        .translate_for_var_name(&req.text, cancel)
        .await
        .map_err(map_engine_error)?;
    to_value(res)
}

async fn handle_text(
    state: &DaemonState,
    params: Value,
    cancel: CancellationToken,
) -> Result<Value, RpcError> {
    let req: TextTranslateRequest = parse_params(params)?;
    let cfg = state.config_snapshot();

    let source_lang = req
        .source_lang
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| cfg.languages.source.clone());

    let explicit_target = req.target_lang.filter(|s| !s.trim().is_empty());
    let target_lang = match explicit_target {
        Some(tgt) => tgt,
        None if source_lang.eq_ignore_ascii_case("auto")
            && cfg.edit_assist.bidirectional_replace =>
        {
            resolve_bidirectional_target(&req.text, &cfg.languages.target, &cfg.languages.secondary)
        }
        None => cfg.languages.target.clone(),
    };

    let item = state
        .engine
        .translate_single(
            &req.text,
            Some(source_lang.as_str()),
            Some(target_lang.as_str()),
            SkipTargetLang::Disabled,
            cancel,
        )
        .await
        .map_err(map_engine_error)?;

    let detected_source_lang = if source_lang.eq_ignore_ascii_case("auto") {
        detect_language(&req.text).to_owned()
    } else {
        source_lang.clone()
    };

    let should_record =
        cfg.sidebar.history_enabled && req.record_history.unwrap_or(true) && !item.skipped;
    if should_record
        && let Err(err) = state
            .cache
            .record_history(HistoryRecord {
                source_text: req.text,
                translated_text: item.text.clone(),
                source_lang: detected_source_lang.clone(),
                target_lang: target_lang.clone(),
                provider_id: item.provider_id.clone(),
                max_entries: cfg.sidebar.max_history_entries,
            })
            .await
    {
        tracing::warn!(error = %err, "failed to record translation history");
    }

    to_value(TextTranslateResponse {
        translated_text: item.text,
        detected_source_lang,
        target_lang,
        provider_id: item.provider_id,
        from_cache: item.from_cache,
    })
}

async fn handle_markdown_render(
    state: &DaemonState,
    params: Value,
    cancel: CancellationToken,
) -> Result<Value, RpcError> {
    let req: MarkdownRenderRequest = parse_params(params)?;
    let cfg = state.config_snapshot();
    state.flush_doc_queue().await;
    let doc = state
        .docs
        .get_snapshot(&req.uri)
        .map_err(map_extract_error)?;
    check_doc_version(&doc, req.version)?;

    let view_mode = req.view_mode.unwrap_or(cfg.markdown.default_view_mode);
    let blocks = parse_markdown(doc.text());
    let items = collect_translatable_items(&blocks, &req.known_block_hashes);

    if items.is_empty() {
        let response =
            build_render_response(&blocks, &req.known_block_hashes, &HashMap::new(), view_mode);
        return to_value(response);
    }

    let texts: Vec<String> = items.iter().map(|item| item.text.clone()).collect();
    let batch_res = state
        .engine
        .translate_batch(
            BatchTranslateRequest {
                items: texts,
                source_lang: Some(cfg.languages.source.clone()),
                target_lang: Some(cfg.languages.target.clone()),
                skip_target_lang: SkipTargetLang::from(cfg.languages.skip_if_target_lang),
                mode: TranslateMode::Standard,
            },
            cancel,
        )
        .await
        .map_err(map_engine_error)?;

    let mut translated_map: HashMap<String, Vec<String>> = HashMap::new();
    for (item, translated) in items.into_iter().zip(batch_res.items) {
        let entry = translated_map.entry(item.block_hash).or_default();
        if entry.len() <= item.segment_index {
            entry.resize_with(item.segment_index + 1, String::new);
        }
        entry[item.segment_index] = translated.text;
    }

    let mut response =
        build_render_response(&blocks, &req.known_block_hashes, &translated_map, view_mode);
    response.cache_hits = batch_res.cache_hits;
    response.network_translated = batch_res.network_translated;
    to_value(response)
}

async fn handle_cache_stats(state: &DaemonState) -> Result<Value, RpcError> {
    let response = state
        .cache
        .stats()
        .await
        .map_err(|err| RpcError::new(INTERNAL_ERROR, format!("cache stats failed: {err}")))?;
    to_value(response)
}

async fn handle_cache_clear(state: &DaemonState) -> Result<Value, RpcError> {
    state
        .cache
        .clear()
        .await
        .map_err(|err| RpcError::new(INTERNAL_ERROR, format!("cache clear failed: {err}")))?;
    Ok(json!({}))
}

async fn handle_history_list(state: &DaemonState, params: Value) -> Result<Value, RpcError> {
    let req: HistoryListRequest = if params.is_null() {
        HistoryListRequest::default()
    } else {
        parse_params(params)?
    };
    let limit = req
        .limit
        .unwrap_or_else(|| state.config_snapshot().sidebar.max_history_entries);
    let entries = state
        .cache
        .list_history(req.query.as_deref(), limit)
        .await
        .map_err(|err| RpcError::new(INTERNAL_ERROR, format!("history list failed: {err}")))?;
    to_value(HistoryListResponse { entries })
}

async fn handle_history_clear(state: &DaemonState) -> Result<Value, RpcError> {
    state
        .cache
        .clear_history()
        .await
        .map_err(|err| RpcError::new(INTERNAL_ERROR, format!("history clear failed: {err}")))?;
    Ok(json!({}))
}

fn parse_params<T: DeserializeOwned>(params: Value) -> Result<T, RpcError> {
    serde_json::from_value(params)
        .map_err(|err| RpcError::new(INVALID_PARAMS, format!("invalid params: {err}")))
}

fn to_value<T: serde::Serialize>(payload: T) -> Result<Value, RpcError> {
    serde_json::to_value(payload)
        .map_err(|err| RpcError::new(INTERNAL_ERROR, format!("serialization failed: {err}")))
}

fn map_extract_error(err: ExtractError) -> RpcError {
    match err {
        ExtractError::DocumentNotSynced(uri) => {
            RpcError::new(DOCUMENT_NOT_SYNCED, format!("document not synced: {uri}"))
        }
        other => RpcError::new(INVALID_PARAMS, other.to_string()),
    }
}

fn check_doc_version(doc: &DocumentSnapshot, expected: Option<i32>) -> Result<(), RpcError> {
    if let Some(version) = expected
        && doc.version() != version
    {
        return Err(RpcError::new(
            INVALID_PARAMS,
            format!(
                "document version mismatch: expected {version}, synced {}",
                doc.version()
            ),
        ));
    }
    Ok(())
}

fn map_engine_error(err: EngineError) -> RpcError {
    match err {
        EngineError::Cancelled => RpcError::new(REQUEST_CANCELLED, "request cancelled"),
        EngineError::AllProvidersRateLimited {
            next_retry_after_secs,
        } => RpcError::with_data(
            ALL_PROVIDERS_RATE_LIMITED,
            err.to_string(),
            json!({ "nextRetryAfterSecs": next_retry_after_secs }),
        ),
        EngineError::Config(_) | EngineError::NoProvidersConfigured => {
            RpcError::new(INVALID_CONFIG, err.to_string())
        }
        EngineError::Store(_) => RpcError::new(INTERNAL_ERROR, err.to_string()),
        other => RpcError::new(PROVIDER_ERROR, other.to_string()),
    }
}

/// Register a cancellation token for `id` and remove it on drop only if the
/// stored entry still matches this request's unique identity.
pub(crate) struct InFlightGuard {
    state: Arc<DaemonState>,
    id: RequestId,
    identity: Arc<()>,
}

impl InFlightGuard {
    pub(crate) fn register(
        state: Arc<DaemonState>,
        id: RequestId,
        parent: &CancellationToken,
    ) -> Option<(Self, CancellationToken)> {
        let token = parent.child_token();
        let identity = Arc::new(());
        let inserted = match state.in_flight.entry(id.clone()) {
            Entry::Occupied(_) => false,
            Entry::Vacant(slot) => {
                slot.insert(TrackedRequest {
                    token: token.clone(),
                    identity: Arc::clone(&identity),
                });
                true
            }
        };
        inserted.then_some((
            Self {
                state,
                id,
                identity,
            },
            token,
        ))
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let identity = Arc::clone(&self.identity);
        self.state.in_flight.remove_if(&self.id, |_, current| {
            Arc::ptr_eq(&current.identity, &identity)
        });
    }
}
