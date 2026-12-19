//! Google Translate v2 (`translateHtml`) provider adapter.

use std::fmt;

use reqwest::Client;
use rstrans_protocol::config::{BatchConfig, ProviderType, RateLimitConfig};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::error::EngineError;
use crate::protect::ProtectionStyle;
use crate::providers::{
    ProviderFuture, TRANSIENT_RETRY_DELAY, TranslateMode, TranslationProvider,
    build_http_client_for_url, classify_http_error, is_captcha_response, map_reqwest_error,
    normalize_base_url,
};

/// Default base URL for Google Translate v2.
pub const DEFAULT_BASE_URL: &str = "https://translate-pa.googleapis.com";

/// Public Website Translator API key embedded in Google's `translate_a/element.js`.
///
/// `translate-pa.googleapis.com/v1/translateHtml` rejects unregistered callers with HTTP 403
/// unless `X-Goog-Api-Key` is provided. Users may still override this via `apiKey` / `apiKeyEnv`.
pub const DEFAULT_PUBLIC_API_KEY: &str = "AIzaSyATBXajvzQLTDHEQbcpq0Ihe0vWDHmO520";

/// Google Translate mobile/web `v1/translateHtml` backend.
pub struct Google2Provider {
    id: String,
    endpoint: String,
    api_key: String,
    client: Client,
}

impl fmt::Debug for Google2Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Google2Provider")
            .field("id", &self.id)
            .field("endpoint", &self.endpoint)
            .field("api_key", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl Google2Provider {
    /// Construct a new [`Google2Provider`] targeting `{base_url}/v1/translateHtml`.
    pub fn new(
        id: String,
        base_url: &str,
        api_key: Option<String>,
        proxy: Option<&str>,
        timeout_ms: u64,
    ) -> Result<Self, EngineError> {
        let endpoint = format!("{}/v1/translateHtml", normalize_base_url(base_url));
        let client = build_http_client_for_url(&endpoint, proxy, timeout_ms)?;
        let resolved_key = api_key
            .map(|k| k.trim().to_owned())
            .filter(|k| !k.is_empty())
            .unwrap_or_else(|| DEFAULT_PUBLIC_API_KEY.to_owned());
        Ok(Self {
            id,
            endpoint,
            api_key: resolved_key,
            client,
        })
    }

    async fn send_once(
        &self,
        items: &[String],
        source_lang: &str,
        target_lang: &str,
        cancel: &CancellationToken,
    ) -> Result<Vec<String>, EngineError> {
        let src = if source_lang.trim().is_empty() {
            "auto"
        } else {
            source_lang.trim()
        };
        let payload = json!([[items, src, target_lang], "wt_lib"]);
        let serialized = serde_json::to_string(&payload).map_err(|err| {
            EngineError::InvalidResponse(format!("failed to serialize google2 payload: {err}"))
        })?;

        let req = self
            .client
            .post(&self.endpoint)
            .header(reqwest::header::CONTENT_TYPE, "application/json+protobuf")
            .header("X-Goog-Api-Key", &self.api_key)
            .body(serialized);

        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(EngineError::Cancelled),
            res = req.send() => res.map_err(|err| map_reqwest_error(&err))?,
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

        parse_google2_response(&body, items.len())
    }
}

impl TranslationProvider for Google2Provider {
    fn id(&self) -> &str {
        &self.id
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::Google2
    }

    fn protection_style(&self) -> ProtectionStyle {
        ProtectionStyle::HtmlSpan
    }

    fn default_batch(&self) -> BatchConfig {
        BatchConfig {
            max_items: 50,
            max_chars: 5000,
        }
    }

    fn default_rate_limit(&self) -> RateLimitConfig {
        RateLimitConfig {
            max_concurrency: 2,
            requests_per_sec: 3.0,
            burst: 6,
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
            if items.is_empty() {
                return Ok(Vec::new());
            }

            let first = self
                .send_once(items, source_lang, target_lang, &cancel)
                .await;
            match first {
                Ok(translations) => Ok(translations),
                // Never retry 429, CAPTCHA, 403, 401, cancellation, or Timeout (which would
                // double worst-case stall while holding ProbeGuard and RateLimitPermit).
                Err(err) if matches!(err, EngineError::Timeout) || !err.is_retryable() => Err(err),
                Err(_) => {
                    tokio::select! {
                        biased;
                        () = cancel.cancelled() => return Err(EngineError::Cancelled),
                        () = tokio::time::sleep(TRANSIENT_RETRY_DELAY) => {}
                    }
                    self.send_once(items, source_lang, target_lang, &cancel)
                        .await
                }
            }
        })
    }
}

/// Parse Google `translateHtml` JSON response `[[["translated1", ...], ...]]` or `[["t1", ...]]`.
fn parse_google2_response(body: &str, expected_len: usize) -> Result<Vec<String>, EngineError> {
    let root: serde_json::Value = serde_json::from_str(body)
        .map_err(|err| EngineError::InvalidResponse(format!("invalid google2 JSON: {err}")))?;

    let outer = root
        .get(0)
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| {
            EngineError::InvalidResponse("google2 response missing outer array at [0]".to_owned())
        })?;

    // Standard payload shape: [[["translated", ...], ...]] or [["translated1", "translated2"]]
    let mut results = Vec::with_capacity(expected_len);
    if outer.len() == expected_len && outer.iter().all(serde_json::Value::is_string) {
        for val in outer {
            results.push(val.as_str().unwrap_or_default().to_owned());
        }
        return Ok(results);
    }

    // Alternate nested shape: [[["t1", "t2", ...]]] or [[["t1", "s1"], ["t2", "s2"], ...]]
    if outer.len() == 1
        && let Some(inner) = outer.first().and_then(serde_json::Value::as_array)
        && inner.len() == expected_len
    {
        let mut nested_results = Vec::with_capacity(expected_len);
        let mut ok = true;
        for entry in inner {
            if let Some(s) = extract_google2_entry(entry) {
                nested_results.push(s.to_owned());
            } else {
                ok = false;
                break;
            }
        }
        if ok {
            return Ok(nested_results);
        }
    }

    // Per-item array shape: [[["t1", ...], ["t2", ...]]]
    if outer.len() == expected_len {
        let mut ok = true;
        for entry in outer {
            if let Some(s) = extract_google2_entry(entry) {
                results.push(s.to_owned());
            } else {
                ok = false;
                break;
            }
        }
        if ok {
            return Ok(results);
        }
    }

    Err(EngineError::InvalidResponse(format!(
        "google2 response item count mismatch (expected {expected_len})"
    )))
}

fn extract_google2_entry(entry: &serde_json::Value) -> Option<&str> {
    if let Some(s) = entry.as_str() {
        Some(s)
    } else {
        entry
            .as_array()
            .and_then(|arr| arr.first())
            .and_then(serde_json::Value::as_str)
    }
}
