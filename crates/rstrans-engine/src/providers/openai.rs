//! OpenAI-compatible chat completions translation adapter.

use std::fmt::{self, Write as _};

use reqwest::Client;
use rstrans_protocol::config::{BatchConfig, ProviderConfig, ProviderType, RateLimitConfig};
use serde::Deserialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::error::EngineError;
use crate::protect::ProtectionStyle;
use crate::providers::{
    ProviderFuture, TranslateMode, TranslationProvider, build_http_client_for_url,
    classify_http_error, detect_captcha_html, is_localhost_url, map_reqwest_error,
    normalize_base_url, resolve_endpoint,
};

/// Default base URL for OpenAI-compatible API calls (`DeepSeek`).
pub const DEFAULT_BASE_URL: &str = "https://api.deepseek.com/v1";
/// Default model identifier.
pub const DEFAULT_MODEL: &str = "deepseek-chat";

/// OpenAI-compatible chat completions backend.
pub struct OpenAiProvider {
    id: String,
    endpoint: String,
    model: String,
    api_key: Option<String>,
    client: Client,
}

impl fmt::Debug for OpenAiProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted = self.api_key.as_ref().map(|_| "[REDACTED]");
        f.debug_struct("OpenAiProvider")
            .field("id", &self.id)
            .field("endpoint", &self.endpoint)
            .field("model", &self.model)
            .field("api_key", &redacted)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct TranslationsEnvelope {
    translations: Vec<String>,
}

impl OpenAiProvider {
    /// Construct an [`OpenAiProvider`] from runtime [`ProviderConfig`].
    ///
    /// Resolves `api_key` directly from `cfg.api_key`, falling back to `cfg.api_key_env`.
    /// Rejects missing API keys for non-localhost endpoints with [`EngineError::Config`].
    pub fn from_config(
        cfg: &ProviderConfig,
        proxy: Option<&str>,
        timeout_ms: u64,
    ) -> Result<Self, EngineError> {
        let base_url = resolve_endpoint(cfg, DEFAULT_BASE_URL);
        let model = cfg
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_MODEL)
            .to_owned();

        let api_key = cfg
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                cfg.api_key_env
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .and_then(|env_name| std::env::var(env_name).ok())
                    .map(|val| val.trim().to_owned())
                    .filter(|val| !val.is_empty())
            });

        if api_key.is_none() && !is_localhost_url(&base_url) {
            return Err(EngineError::Config(format!(
                "provider {:?} requires an API key for non-localhost endpoint {base_url:?}",
                cfg.id
            )));
        }

        let endpoint = format!("{}/chat/completions", normalize_base_url(&base_url));
        let client = build_http_client_for_url(&endpoint, proxy, timeout_ms)?;
        Ok(Self {
            id: cfg.id.clone(),
            endpoint,
            model,
            api_key,
            client,
        })
    }

    async fn call_chat(
        &self,
        items: &[String],
        source_lang: &str,
        target_lang: &str,
        glossary_prompt: Option<&str>,
        mode: TranslateMode,
        cancel: &CancellationToken,
    ) -> Result<String, EngineError> {
        let system_prompt =
            build_system_prompt(items.len(), source_lang, target_lang, glossary_prompt, mode);
        let user_payload = serde_json::to_string(items).map_err(|err| {
            EngineError::InvalidResponse(format!("failed to serialize prompt items: {err}"))
        })?;

        let body = json!({
            "model": self.model,
            "temperature": 0.1,
            "response_format": { "type": "json_object" },
            "messages": [
                { "role": "system", "content": system_prompt },
                { "role": "user", "content": user_payload }
            ]
        });

        let mut req = self.client.post(&self.endpoint).json(&body);
        if let Some(key) = &self.api_key {
            req = req.bearer_auth(key);
        }

        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(EngineError::Cancelled),
            res = req.send() => res.map_err(|err| map_reqwest_error(&err))?,
        };

        let status = response.status();
        let headers = response.headers().clone();
        let resp_body = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(EngineError::Cancelled),
            res = response.text() => res.map_err(|err| map_reqwest_error(&err))?,
        };

        if !status.is_success() {
            return Err(classify_http_error(status, &headers, &resp_body));
        }

        if detect_captcha_html(&resp_body) {
            return Err(EngineError::CaptchaDetected);
        }

        extract_assistant_content(&resp_body)
    }

    async fn translate_single_fallback(
        &self,
        item: &str,
        source_lang: &str,
        target_lang: &str,
        glossary_prompt: Option<&str>,
        mode: TranslateMode,
        cancel: &CancellationToken,
    ) -> Result<String, EngineError> {
        let single = [item.to_owned()];
        let content = self
            .call_chat(
                &single,
                source_lang,
                target_lang,
                glossary_prompt,
                mode,
                cancel,
            )
            .await?;
        if let Ok(vec) = parse_translations_json(&content, 1)
            && let Some(first) = vec.into_iter().next()
        {
            return Ok(first);
        }
        Ok(strip_code_fence(&content).trim().to_owned())
    }
}

impl TranslationProvider for OpenAiProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::OpenaiCompatible
    }

    fn protection_style(&self) -> ProtectionStyle {
        ProtectionStyle::OpaqueToken
    }

    fn default_batch(&self) -> BatchConfig {
        BatchConfig {
            max_items: 20,
            max_chars: 4000,
        }
    }

    fn default_rate_limit(&self) -> RateLimitConfig {
        RateLimitConfig {
            max_concurrency: 4,
            requests_per_sec: 8.0,
            burst: 16,
        }
    }

    fn translate_batch<'a>(
        &'a self,
        items: &'a [String],
        source_lang: &'a str,
        target_lang: &'a str,
        glossary_prompt: Option<&'a str>,
        mode: TranslateMode,
        cancel: CancellationToken,
    ) -> ProviderFuture<'a, Result<Vec<String>, EngineError>> {
        Box::pin(async move {
            if items.is_empty() {
                return Ok(Vec::new());
            }

            let content = self
                .call_chat(
                    items,
                    source_lang,
                    target_lang,
                    glossary_prompt,
                    mode,
                    &cancel,
                )
                .await?;

            match parse_translations_json(&content, items.len()) {
                Ok(parsed) => Ok(parsed),
                Err(_) if items.len() == 1 => {
                    let plain = strip_code_fence(&content).trim().to_owned();
                    if plain.is_empty() {
                        Err(EngineError::InvalidResponse(
                            "openai returned empty single-item response".to_owned(),
                        ))
                    } else {
                        Ok(vec![plain])
                    }
                }
                Err(parse_err) if items.len() > 1 => {
                    tracing::warn!(
                        provider = %self.id,
                        error = %parse_err,
                        batch_len = items.len(),
                        "openai batch JSON mismatch; falling back to single-item calls"
                    );
                    let mut fallback = Vec::with_capacity(items.len());
                    for item in items {
                        let single = self
                            .translate_single_fallback(
                                item,
                                source_lang,
                                target_lang,
                                glossary_prompt,
                                mode,
                                &cancel,
                            )
                            .await?;
                        fallback.push(single);
                    }
                    Ok(fallback)
                }
                Err(parse_err) => Err(parse_err),
            }
        })
    }
}

fn build_system_prompt(
    item_count: usize,
    source_lang: &str,
    target_lang: &str,
    glossary_prompt: Option<&str>,
    mode: TranslateMode,
) -> String {
    let src_desc = if source_lang.trim().is_empty() || source_lang.eq_ignore_ascii_case("auto") {
        "the detected source language"
    } else {
        source_lang.trim()
    };

    let mut prompt = match mode {
        TranslateMode::Standard => format!(
            "You are a precise software-engineering translator translating source code comments, \
             docstrings, UI strings, and technical prose from {src_desc} to {target_lang}. \
             Preserve all placeholder tokens like __RST0__, __RST1__, code syntax, URLs, and \
             line breaks verbatim."
        ),
        TranslateMode::VarName => format!(
            "You are a software-engineering naming assistant. Translate each input phrase from \
             {src_desc} into a concise, natural English phrase (2 to 4 words, no punctuation) \
             suitable for forming a programming identifier."
        ),
    };

    if let Some(glossary) = glossary_prompt.map(str::trim).filter(|s| !s.is_empty()) {
        prompt.push('\n');
        prompt.push_str(glossary);
    }

    let _ = write!(
        prompt,
        "\nThe user message is a JSON array of {item_count} strings. \
         Respond ONLY with a valid JSON object matching {{\"translations\":[...]}} containing \
         EXACTLY {item_count} translated strings in the same order."
    );
    prompt
}

fn extract_assistant_content(body: &str) -> Result<String, EngineError> {
    let root: serde_json::Value = serde_json::from_str(body)
        .map_err(|err| EngineError::InvalidResponse(format!("invalid openai JSON: {err}")))?;

    root.get("choices")
        .and_then(serde_json::Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|first| first.get("message"))
        .and_then(|msg| msg.get("content"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| {
            EngineError::InvalidResponse(
                "openai response missing choices[0].message.content".to_owned(),
            )
        })
}

fn parse_translations_json(content: &str, expected_len: usize) -> Result<Vec<String>, EngineError> {
    let cleaned = strip_code_fence(content).trim();
    let envelope: TranslationsEnvelope = serde_json::from_str(cleaned).map_err(|err| {
        EngineError::InvalidResponse(format!("invalid translations JSON envelope: {err}"))
    })?;

    if envelope.translations.len() != expected_len {
        return Err(EngineError::InvalidResponse(format!(
            "translations array length mismatch (expected {expected_len}, got {})",
            envelope.translations.len()
        )));
    }
    Ok(envelope.translations)
}

fn strip_code_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest
            .find('\n')
            .map_or(rest, |idx| rest.get(idx + 1..).unwrap_or_default());
        after_lang.strip_suffix("```").map_or(after_lang, str::trim)
    } else {
        trimmed
    }
}
