//! JSON-RPC 2.0 request and notification dispatcher for `rstrans-daemon`.

use std::collections::HashMap;
use std::sync::Arc;

use dashmap::mapref::entry::Entry;
use rstrans_cache::HistoryRecord;
use rstrans_engine::error::EngineError;
use rstrans_engine::lang::{
    base_lang, detect_language, is_noise_text, is_target_language, resolve_bidirectional_target,
};
use rstrans_engine::pipeline::{BatchTranslateRequest, PartialBatchOutcome, SkipTargetLang};
use rstrans_engine::providers::TranslateMode;
use rstrans_extract::{
    CommentBlock, DocumentSnapshot, ExtractError, MergeLineComments, clean_lsp_markdown,
    format_comment_replacement, format_string_replacement_for_language, is_meaningful_string,
    reflow_translation_for_viewport,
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
use crate::state::{DaemonState, TrackedRequest};

/// Handle a fire-and-forget JSON-RPC notification synchronously on the reader loop
/// without blocking on tree-sitter parsing or disk I/O.
pub(crate) fn handle_notification(state: &Arc<DaemonState>, notif: RpcNotification) {
    match notif.method.as_str() {
        methods::DOC_SYNC => match parse_params::<DocSyncParams>(notif.params) {
            Ok(params) => {
                state.doc_queue.enqueue_sync(params);
            }
            Err(err) => {
                tracing::warn!(error = %err.message, "invalid doc/sync params");
            }
        },
        methods::DOC_CLOSE => match parse_params::<DocCloseParams>(notif.params) {
            Ok(params) => {
                state.doc_queue.enqueue_close(params.uri);
            }
            Err(err) => {
                tracing::warn!(error = %err.message, "invalid doc/close params");
            }
        },
        methods::CANCEL_REQUEST => match parse_params::<CancelParams>(notif.params) {
            Ok(params) => {
                if let Some(tracked) = state.in_flight.get(&params.id) {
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
            to_value(state.engine.status_snapshot())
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

    let base_glossary = std::mem::take(&mut effective_cfg.glossary);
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
        if let Ok(Some((sel, selected))) = extract_selection_range(doc, req.selection) {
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
        let mut joined = String::new();
        for d in req
            .diagnostics
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            if !joined.is_empty() {
                joined.push('\n');
            }
            joined.push_str(d);
        }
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
    let (source_lang, target_lang) = resolve_lang_pair(cfg, &original_text);

    let skip_flag = if cfg.edit_assist.bidirectional_replace {
        SkipTargetLang::Disabled
    } else {
        SkipTargetLang::from(cfg.languages.skip_if_target_lang)
    };

    let item = state
        .engine
        .translate_single(
            &original_text,
            Some(source_lang.as_str()),
            Some(target_lang.as_str()),
            skip_flag,
            cancel,
        )
        .await
        .map_err(map_engine_error)?;

    let skipped = item.skipped || is_unchanged_translation(&original_text, &item.text);
    let replacement_text = (!skipped).then(|| item.text.clone());
    to_value(HoverResponse {
        target_kind: HoverTargetKind::Selection,
        range: Some(range),
        original_text,
        translated_text: item.text,
        display_mode: cfg.hover.content_mode,
        provider_id: item.provider_id,
        from_cache: item.from_cache,
        replacement_text,
        skipped,
    })
}

async fn hover_for_comment(
    state: &DaemonState,
    cfg: &RuntimeConfig,
    block: CommentBlock,
    cancel: CancellationToken,
) -> Result<Value, RpcError> {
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

    let skipped = item.skipped || is_unchanged_translation(&block.clean_text, &item.text);
    let replacement_text = (!skipped).then(|| {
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
        skipped,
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

    let skipped = item.skipped || is_unchanged_translation(content, &item.text);
    let replacement_text = (!skipped)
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
        skipped,
    })
}

fn resolve_lang_pair(cfg: &RuntimeConfig, text: &str) -> (String, String) {
    let target = resolve_target_lang(cfg, text);
    let source = if cfg.edit_assist.bidirectional_replace
        && base_lang(&cfg.languages.source) == base_lang(&target)
    {
        if base_lang(&cfg.languages.target) == base_lang(&target) {
            "auto".to_owned()
        } else {
            cfg.languages.target.clone()
        }
    } else {
        cfg.languages.source.clone()
    };
    (source, target)
}

fn resolve_target_lang(cfg: &RuntimeConfig, text: &str) -> String {
    if cfg.edit_assist.bidirectional_replace {
        resolve_bidirectional_target(text, &cfg.languages.target, &cfg.languages.secondary)
    } else {
        cfg.languages.target.clone()
    }
}

fn is_unchanged_translation(original: &str, translated: &str) -> bool {
    original
        .split_whitespace()
        .eq(translated.split_whitespace())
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
    let lsp_active = iter
        .next()
        .filter(|i| !i.skipped && !is_unchanged_translation(&lsp_prose, &i.text));
    let diag_active = iter
        .next()
        .filter(|i| !i.skipped && !is_unchanged_translation(&diag_prose, &i.text));

    let skipped = lsp_active.is_none() && diag_active.is_none();
    let target_kind = if lsp_active.is_none() && diag_active.is_some() {
        HoverTargetKind::Diagnostic
    } else {
        HoverTargetKind::Lsp
    };
    let header = diagnostics_header(&cfg.languages.target);
    let original_text = format!("{lsp_prose}\n\n{diag_prose}");
    let from_cache = lsp_active.as_ref().is_some_and(|i| i.from_cache)
        || diag_active.as_ref().is_some_and(|i| i.from_cache);

    let (translated_text, provider_id) = match (lsp_active, diag_active) {
        (Some(l), Some(d)) => (
            format!("{}\n\n---\n{header}\n{}", l.text, d.text),
            l.provider_id,
        ),
        (Some(l), None) => (l.text, l.provider_id),
        (None, Some(d)) => (format!("{header}\n{}", d.text), d.provider_id),
        (None, None) => (lsp_prose, "skip".to_owned()),
    };

    to_value(HoverResponse {
        target_kind,
        range: None,
        original_text,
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

    let skipped = item.skipped || is_unchanged_translation(&prose, &item.text);
    to_value(HoverResponse {
        target_kind,
        range: None,
        original_text: prose,
        translated_text: item.text,
        display_mode,
        provider_id: item.provider_id,
        from_cache: item.from_cache,
        replacement_text: None,
        skipped,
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
        // Already filtered by `is_noise_text` and `is_target_language` above.
        skip_target_lang: SkipTargetLang::Disabled,
        mode: TranslateMode::Standard,
    };

    match state
        .engine
        .translate_batch_partial(batch_req, cancel)
        .await
    {
        Ok(PartialBatchOutcome::Complete(res)) => to_value(ViewportResponse {
            comments: render_viewport_comments(
                candidate_blocks,
                res.items.into_iter().map(Some),
                max_line_width,
                ViewportRenderMode::AllTranslated,
            ),
            skipped_target_lang,
            cache_hits: res.cache_hits,
            network_translated: res.network_translated,
            all_providers_cooling: false,
            next_retry_after_secs: None,
        }),
        Ok(PartialBatchOutcome::RateLimited {
            next_retry_after_secs,
            items,
            cache_hits,
            ..
        }) => to_value(ViewportResponse {
            comments: render_viewport_comments(
                candidate_blocks,
                items.into_iter(),
                max_line_width,
                ViewportRenderMode::CacheOnly,
            ),
            skipped_target_lang,
            cache_hits,
            network_translated: 0,
            all_providers_cooling: true,
            next_retry_after_secs: Some(next_retry_after_secs),
        }),
        Err(err) => Err(map_engine_error(err)),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewportRenderMode {
    AllTranslated,
    CacheOnly,
}

fn render_viewport_comments(
    blocks: Vec<CommentBlock>,
    items: impl Iterator<Item = Option<rstrans_engine::BatchTranslateItem>>,
    max_line_width: usize,
    mode: ViewportRenderMode,
) -> Vec<RenderedComment> {
    let mut comments = Vec::with_capacity(blocks.len());
    for (block, maybe_item) in blocks.into_iter().zip(items) {
        let Some(item) = maybe_item else {
            continue;
        };
        if item.skipped
            || item.text.trim().is_empty()
            || is_unchanged_translation(&block.clean_text, &item.text)
            || (mode == ViewportRenderMode::CacheOnly && !item.from_cache)
        {
            continue;
        }
        let lines = reflow_translation_for_viewport(&block, &item.text, max_line_width);
        comments.push(RenderedComment {
            block_range: block.range,
            lines,
            full_translation: item.text,
            provider_id: item.provider_id,
            from_cache: item.from_cache,
        });
    }
    comments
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
    let (source_lang, target_lang) = resolve_lang_pair(&cfg, &target.source_text);

    let item = state
        .engine
        .translate_single(
            &target.source_text,
            Some(source_lang.as_str()),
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

fn extract_selection_range(
    doc: &DocumentSnapshot,
    selection: Option<Range>,
) -> Result<Option<(Range, String)>, ExtractError> {
    let Some(sel) = selection else {
        return Ok(None);
    };
    if sel.start == sel.end {
        return Ok(None);
    }
    let text = doc.slice_range(sel)?;
    if text.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some((sel, text)))
}

fn resolve_replace_target(
    doc: &DocumentSnapshot,
    req: &ReplaceRequest,
) -> Result<ReplaceTarget, RpcError> {
    if let Some((sel, text)) =
        extract_selection_range(doc, req.selection).map_err(map_extract_error)?
    {
        return Ok(ReplaceTarget {
            range: sel,
            source_text: text,
            kind: ReplaceTargetKind::Selection,
        });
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
        source_lang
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

    let mut translated_map: HashMap<String, Vec<String>> = HashMap::with_capacity(items.len());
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
        self.state.in_flight.remove_if(&self.id, |_, current| {
            Arc::ptr_eq(&current.identity, &self.identity)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{ViewportRenderMode, is_unchanged_translation, render_viewport_comments};
    use rstrans_engine::BatchTranslateItem;
    use rstrans_extract::DocStore;
    use rstrans_protocol::{DocSyncParams, Position, Range};

    #[test]
    fn unchanged_translation_ignores_whitespace_differences() {
        assert!(is_unchanged_translation(
            "@brief 获取物品的估计数量\n@param item 要查找的项目",
            "  @brief 获取物品的估计数量\n\n@param item   要查找的项目  "
        ));
        assert!(!is_unchanged_translation(
            "Resets the sketch to initial empty state",
            "将草图重置为初始空白状态"
        ));
    }

    #[test]
    fn render_viewport_comments_skips_unchanged_translations() {
        let store = DocStore::new();
        let _ = store.sync(
            DocSyncParams {
                uri: "file:///test.rs".to_owned(),
                language_id: "rust".to_owned(),
                version: 1,
                text: "/// @brief 计数\nfn a() {}\n/// Reset state\nfn b() {}\n".to_owned(),
            },
            1024 * 1024,
        );
        let snapshot = store.get_snapshot("file:///test.rs").expect("snapshot");
        let blocks = snapshot.comments_in_ranges(
            &[Range {
                start: Position {
                    line: 0,
                    character: 0,
                },
                end: Position {
                    line: 5,
                    character: 0,
                },
            }],
            0,
        );
        assert_eq!(blocks.len(), 2);

        let items = vec![
            Some(BatchTranslateItem {
                text: "@brief 计数".to_owned(),
                provider_id: "google2".to_owned(),
                from_cache: true,
                skipped: false,
            }),
            Some(BatchTranslateItem {
                text: "重置状态".to_owned(),
                provider_id: "google2".to_owned(),
                from_cache: false,
                skipped: false,
            }),
        ];

        let rendered = render_viewport_comments(
            blocks,
            items.into_iter(),
            80,
            ViewportRenderMode::AllTranslated,
        );
        assert_eq!(rendered.len(), 1);
        assert_eq!(rendered[0].full_translation, "重置状态");
    }

    #[test]
    fn render_viewport_comments_cache_only_and_skipped_filtering() {
        let store = DocStore::new();
        let _ = store.sync(
            DocSyncParams {
                uri: "file:///cache_only.rs".to_owned(),
                language_id: "rust".to_owned(),
                version: 1,
                text: "/// First\nfn a() {}\n/// Second\nfn b() {}\n/// Third\nfn c() {}\n"
                    .to_owned(),
            },
            1024 * 1024,
        );
        let snapshot = store
            .get_snapshot("file:///cache_only.rs")
            .expect("snapshot");
        let blocks = snapshot.comments_in_ranges(
            &[Range {
                start: Position {
                    line: 0,
                    character: 0,
                },
                end: Position {
                    line: 10,
                    character: 0,
                },
            }],
            0,
        );
        assert_eq!(blocks.len(), 3);

        let items = vec![
            Some(BatchTranslateItem {
                text: "第一".to_owned(),
                provider_id: "google2".to_owned(),
                from_cache: true,
                skipped: false,
            }),
            Some(BatchTranslateItem {
                text: "第二".to_owned(),
                provider_id: "google2".to_owned(),
                from_cache: false,
                skipped: false,
            }),
            None,
        ];

        let rendered =
            render_viewport_comments(blocks, items.into_iter(), 80, ViewportRenderMode::CacheOnly);
        assert_eq!(rendered.len(), 1);
        assert_eq!(rendered[0].full_translation, "第一");
    }

    #[test]
    fn diagnostics_header_localizes_zh_and_defaults_to_english() {
        assert_eq!(
            super::diagnostics_header("zh-CN"),
            "**诊断:**",
            "zh-CN should localize header"
        );
        assert_eq!(
            super::diagnostics_header("ZH-tw"),
            "**诊断:**",
            "ZH-tw should localize header case-insensitively"
        );
        assert_eq!(
            super::diagnostics_header("en"),
            "**Diagnostics:**",
            "en should use English header"
        );
        assert_eq!(
            super::diagnostics_header("ja"),
            "**Diagnostics:**",
            "non-zh should default to English header"
        );
    }
    #[test]
    fn resolve_target_lang_respects_bidirectional_flag() {
        let mut cfg = rstrans_protocol::config::RuntimeConfig::default();
        cfg.languages.target = "zh-CN".to_owned();
        cfg.languages.secondary = "en".to_owned();

        cfg.edit_assist.bidirectional_replace = false;
        assert_eq!(
            super::resolve_target_lang(&cfg, "这是一段中文注释"),
            "zh-CN",
            "disabled bidirectional mode must keep primary target"
        );

        cfg.edit_assist.bidirectional_replace = true;
        assert_eq!(
            super::resolve_target_lang(&cfg, "这是一段中文注释"),
            "en",
            "bidirectional mode must flip target-language text to secondary"
        );
        assert_eq!(
            super::resolve_target_lang(&cfg, "Reset state to empty"),
            "zh-CN",
            "bidirectional mode must keep primary target for foreign text"
        );
    }

    #[test]
    fn resolve_lang_pair_avoids_same_source_and_target_in_bidirectional_mode() {
        let mut cfg = rstrans_protocol::config::RuntimeConfig::default();
        cfg.languages.source = "en".to_owned();
        cfg.languages.target = "zh-CN".to_owned();
        cfg.languages.secondary = "en".to_owned();
        cfg.edit_assist.bidirectional_replace = true;

        assert_eq!(
            super::resolve_lang_pair(&cfg, "这是一段中文注释"),
            ("zh-CN".to_owned(), "en".to_owned())
        );
        assert_eq!(
            super::resolve_lang_pair(&cfg, "Reset state to empty"),
            ("en".to_owned(), "zh-CN".to_owned())
        );

        cfg.languages.source = "zh-CN".to_owned();
        assert_eq!(
            super::resolve_lang_pair(&cfg, "Reset state to empty"),
            ("auto".to_owned(), "zh-CN".to_owned())
        );
    }

    #[test]
    fn error_mappers_assign_expected_rpc_codes() {
        use rstrans_engine::error::EngineError;
        use rstrans_extract::ExtractError;
        use rstrans_protocol::error::{
            ALL_PROVIDERS_RATE_LIMITED, DOCUMENT_NOT_SYNCED, INTERNAL_ERROR, INVALID_CONFIG,
            INVALID_PARAMS, PROVIDER_ERROR, REQUEST_CANCELLED,
        };

        assert_eq!(
            super::map_extract_error(ExtractError::DocumentNotSynced("file:///a.rs".to_owned()))
                .code,
            DOCUMENT_NOT_SYNCED,
            "missing doc should map to DOCUMENT_NOT_SYNCED"
        );
        assert_eq!(
            super::map_engine_error(EngineError::Cancelled).code,
            REQUEST_CANCELLED,
            "cancelled engine error should map to REQUEST_CANCELLED"
        );
        let rate_limited = super::map_engine_error(EngineError::AllProvidersRateLimited {
            next_retry_after_secs: 15,
        });
        assert_eq!(
            rate_limited.code, ALL_PROVIDERS_RATE_LIMITED,
            "rate-limited error should map to ALL_PROVIDERS_RATE_LIMITED"
        );
        assert_eq!(
            rate_limited.data,
            Some(serde_json::json!({ "nextRetryAfterSecs": 15 })),
            "rate-limited error should expose retry delay in data"
        );
        assert_eq!(
            super::map_engine_error(EngineError::NoProvidersConfigured).code,
            INVALID_CONFIG,
            "no providers should map to INVALID_CONFIG"
        );
        assert_eq!(
            super::map_engine_error(EngineError::Store("db down".to_owned())).code,
            INTERNAL_ERROR,
            "store error should map to INTERNAL_ERROR"
        );
        assert_eq!(
            super::map_engine_error(EngineError::InvalidResponse("bad".to_owned())).code,
            PROVIDER_ERROR,
            "provider failure should map to PROVIDER_ERROR"
        );

        let store = DocStore::new();
        let _ = store.sync(
            DocSyncParams {
                uri: "file:///v.rs".to_owned(),
                language_id: "rust".to_owned(),
                version: 3,
                text: "fn main() {}".to_owned(),
            },
            1024,
        );
        let snap = store.get_snapshot("file:///v.rs").expect("snapshot");
        assert!(
            super::check_doc_version(&snap, Some(3)).is_ok(),
            "matching version should succeed"
        );
        assert!(
            super::check_doc_version(&snap, None).is_ok(),
            "unspecified version should succeed"
        );
        assert_eq!(
            super::check_doc_version(&snap, Some(2))
                .expect_err("mismatched version should fail")
                .code,
            INVALID_PARAMS,
            "version mismatch should return INVALID_PARAMS"
        );
    }

    #[tokio::test]
    async fn cancel_request_keeps_entry_until_guard_drops() {
        use std::sync::Arc;
        use tokio::sync::mpsc;

        let (tx_resp, _rx_resp) = mpsc::channel(4);
        let sink = crate::logging::LogSink::new();
        let log_ctrl =
            crate::logging::init_tracing(rstrans_protocol::config::LogLevel::Error, sink);
        let (state, doc_worker) = crate::state::DaemonState::new(
            rstrans_cache::CacheBackend::InMemory,
            rstrans_protocol::config::RuntimeConfig::default(),
            tx_resp,
            log_ctrl,
        )
        .expect("init daemon state");

        let req_id = rstrans_protocol::rpc::RequestId::Number(99);
        let (guard, cancel) = super::InFlightGuard::register(
            Arc::clone(&state),
            req_id.clone(),
            &state.shutdown_token,
        )
        .expect("register request");
        super::handle_notification(
            &state,
            rstrans_protocol::rpc::RpcNotification::new(
                rstrans_protocol::rpc::methods::CANCEL_REQUEST,
                serde_json::json!({ "id": 99 }),
            ),
        );
        assert!(cancel.is_cancelled(), "cancel token must be cancelled");
        assert!(
            state.in_flight.contains_key(&req_id),
            "entry must remain registered until InFlightGuard drops"
        );
        drop(guard);
        assert!(
            !state.in_flight.contains_key(&req_id),
            "entry must be removed when InFlightGuard drops"
        );

        state.doc_queue.close();
        let _ = state.cache.shutdown().await;
        drop(state);
        let _ = doc_worker.await;
    }
}
