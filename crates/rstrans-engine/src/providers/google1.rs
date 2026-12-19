//! Google Translate legacy v1 (`translate_a/single`) provider adapter.

use reqwest::Client;
use rstrans_protocol::config::{BatchConfig, ProviderType, RateLimitConfig};
use tokio_util::sync::CancellationToken;

use crate::error::EngineError;
use crate::protect::ProtectionStyle;
use crate::providers::{
    ProviderFuture, TranslateMode, TranslationProvider, build_http_client_for_url,
    classify_http_error, is_captcha_response, map_reqwest_error, normalize_base_url,
};

/// Default base URL for Google Translate v1.
pub const DEFAULT_BASE_URL: &str = "https://translate.googleapis.com";

/// Google Translate legacy `GET /translate_a/single` backend.
#[derive(Debug)]
pub struct Google1Provider {
    id: String,
    endpoint: String,
    client: Client,
}

impl Google1Provider {
    /// Construct a new [`Google1Provider`] targeting `{base_url}/translate_a/single`.
    pub fn new(
        id: String,
        base_url: &str,
        proxy: Option<&str>,
        timeout_ms: u64,
    ) -> Result<Self, EngineError> {
        let endpoint = format!("{}/translate_a/single", normalize_base_url(base_url));
        let client = build_http_client_for_url(&endpoint, proxy, timeout_ms)?;
        Ok(Self {
            id,
            endpoint,
            client,
        })
    }

    async fn translate_one(
        &self,
        text: &str,
        source_lang: &str,
        target_lang: &str,
        cancel: &CancellationToken,
    ) -> Result<String, EngineError> {
        let src = if source_lang.trim().is_empty() {
            "auto"
        } else {
            source_lang.trim()
        };

        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(EngineError::Cancelled),
            res = self.client
                .get(&self.endpoint)
                .query(&[
                    ("client", "gtx"),
                    ("sl", src),
                    ("tl", target_lang),
                    ("dt", "t"),
                    ("q", text),
                ])
                .send() => res.map_err(|err| map_reqwest_error(&err))?,
        };

        let status = response.status();
        let headers = response.headers().clone();
        let body = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(EngineError::Cancelled),
            res = response.text() => res.map_err(|err| map_reqwest_error(&err))?,
        };

        if !status.is_success() {
            return Err(classify_http_error(status, &headers, &body));
        }

        if is_captcha_response(&headers, &body) {
            return Err(EngineError::CaptchaDetected);
        }

        parse_google1_response(&body)
    }
}

impl TranslationProvider for Google1Provider {
    fn id(&self) -> &str {
        &self.id
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::Google1
    }

    fn protection_style(&self) -> ProtectionStyle {
        ProtectionStyle::OpaqueToken
    }

    fn default_batch(&self) -> BatchConfig {
        BatchConfig {
            max_items: 1,
            max_chars: 1800,
        }
    }

    fn batch_item_cost(&self, item: &str) -> usize {
        percent_encoded_len(item)
    }

    fn default_rate_limit(&self) -> RateLimitConfig {
        RateLimitConfig {
            max_concurrency: 1,
            requests_per_sec: 2.0,
            burst: 4,
        }
    }

    fn translate_batch<'a>(
        &'a self,
        items: &'a [String],
        source_lang: &'a str,
        target_lang: &'a str,
        _glossary_prompt: Option<&'a str>,
        _mode: TranslateMode,
        cancel: CancellationToken,
    ) -> ProviderFuture<'a, Result<Vec<String>, EngineError>> {
        Box::pin(async move {
            let mut results = Vec::with_capacity(items.len());
            for item in items {
                // Zero retries on 429/CAPTCHA/403; abort batch immediately on any error.
                let translated = self
                    .translate_one(item, source_lang, target_lang, &cancel)
                    .await?;
                results.push(translated);
            }
            Ok(results)
        })
    }
}

fn parse_google1_response(body: &str) -> Result<String, EngineError> {
    let root: serde_json::Value = serde_json::from_str(body)
        .map_err(|err| EngineError::InvalidResponse(format!("invalid google1 JSON: {err}")))?;

    let segments = root
        .get(0)
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| {
            EngineError::InvalidResponse("google1 response missing segment array at [0]".to_owned())
        })?;

    let mut out = String::new();
    for seg in segments {
        if let Some(piece) = seg.get(0).and_then(serde_json::Value::as_str) {
            out.push_str(piece);
        }
    }
    if !segments.is_empty() && out.is_empty() {
        return Err(EngineError::InvalidResponse(
            "google1 response contained no translatable string segments".to_owned(),
        ));
    }
    Ok(out)
}

/// Compute the percent-encoded byte length of `text` as sent in an HTTP GET query string.
pub(crate) fn percent_encoded_len(text: &str) -> usize {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                1
            } else {
                3
            }
        })
        .sum()
}
