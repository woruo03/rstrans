//! Microsoft Edge / Bing Translator provider adapter with mutex-guarded JWT caching
//! and 1-shot `401` token refresh.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reqwest::{Client, StatusCode};
use rstrans_protocol::config::{BatchConfig, ProviderType, RateLimitConfig};
use serde::Serialize;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::error::EngineError;
use crate::protect::ProtectionStyle;
use crate::providers::{
    ProviderFuture, TranslateMode, TranslationProvider, build_http_client_for_url,
    classify_http_error, is_captcha_response, map_reqwest_error,
};

/// Default Edge Bing JWT auth endpoint.
pub const DEFAULT_AUTH_URL: &str = "https://edge.microsoft.com/translate/auth";
/// Default Edge Bing translation endpoint.
pub const DEFAULT_TRANSLATE_URL: &str =
    "https://api-edge.cognitive.microsofttranslator.com/translate";

const DEFAULT_JWT_TTL: Duration = Duration::from_secs(300);
const JWT_EXPIRY_MARGIN: Duration = Duration::from_secs(60);
const MIN_JWT_TTL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
struct CachedJwt {
    token: String,
    expires_at: Instant,
}

#[derive(Serialize)]
struct BingItem<'a> {
    #[serde(rename = "Text")]
    text: &'a str,
}

/// Microsoft Bing Translator backend using Edge JWT authentication.
#[derive(Debug)]
pub struct BingProvider {
    id: String,
    auth_url: String,
    translate_url: String,
    client: Client,
    jwt_cache: Arc<Mutex<Option<CachedJwt>>>,
}

impl BingProvider {
    /// Construct a [`BingProvider`] targeting the default Microsoft Edge endpoints.
    pub fn new(id: String, proxy: Option<&str>, timeout_ms: u64) -> Result<Self, EngineError> {
        Self::with_urls(
            id,
            DEFAULT_AUTH_URL.to_owned(),
            DEFAULT_TRANSLATE_URL.to_owned(),
            proxy,
            timeout_ms,
        )
    }

    /// Construct a [`BingProvider`] with explicit auth and translate URLs (for testing/mirrors).
    pub fn with_urls(
        id: String,
        auth_url: String,
        translate_url: String,
        proxy: Option<&str>,
        timeout_ms: u64,
    ) -> Result<Self, EngineError> {
        let client = build_http_client_for_url(&translate_url, proxy, timeout_ms)?;
        Ok(Self {
            id,
            auth_url,
            translate_url,
            client,
            jwt_cache: Arc::new(Mutex::new(None)),
        })
    }

    async fn get_jwt(&self, cancel: &CancellationToken) -> Result<String, EngineError> {
        let mut guard = self.jwt_cache.lock().await;
        if let Some(cached) = guard.as_ref()
            && Instant::now() < cached.expires_at
        {
            return Ok(cached.token.clone());
        }
        let fresh = self.fetch_jwt_locked(cancel).await?;
        *guard = Some(fresh.clone());
        Ok(fresh.token)
    }

    /// Refresh JWT strictly once if the cached token still equals `stale_token`.
    async fn refresh_jwt_after_401(
        &self,
        stale_token: &str,
        cancel: &CancellationToken,
    ) -> Result<String, EngineError> {
        let mut guard = self.jwt_cache.lock().await;
        if let Some(cached) = guard.as_ref()
            && cached.token != stale_token
            && Instant::now() < cached.expires_at
        {
            // Another concurrent caller already refreshed the token.
            return Ok(cached.token.clone());
        }
        let fresh = self.fetch_jwt_locked(cancel).await?;
        *guard = Some(fresh.clone());
        Ok(fresh.token)
    }

    async fn fetch_jwt_locked(&self, cancel: &CancellationToken) -> Result<CachedJwt, EngineError> {
        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(EngineError::Cancelled),
            res = self.client.get(&self.auth_url).send() => res.map_err(|err| map_reqwest_error(&err))?,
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

        let token = body.trim().to_owned();
        if token.is_empty() {
            return Err(EngineError::InvalidResponse(
                "bing auth endpoint returned empty JWT".to_owned(),
            ));
        }

        let ttl = compute_jwt_ttl(&token);
        Ok(CachedJwt {
            token,
            expires_at: Instant::now() + ttl,
        })
    }

    async fn send_translate(
        &self,
        items: &[String],
        source_lang: &str,
        target_lang: &str,
        jwt: &str,
        cancel: &CancellationToken,
    ) -> Result<Vec<String>, EngineError> {
        let body_items: Vec<BingItem<'_>> = items
            .iter()
            .map(|text| BingItem {
                text: text.as_str(),
            })
            .collect();

        let normalized_target = normalize_bing_lang(target_lang);
        let mut query = vec![
            ("api-version", "3.0"),
            ("to", normalized_target),
            ("textType", "html"),
        ];
        let trimmed_src = source_lang.trim();
        if !trimmed_src.is_empty() && !trimmed_src.eq_ignore_ascii_case("auto") {
            query.push(("from", normalize_bing_lang(trimmed_src)));
        }

        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(EngineError::Cancelled),
            res = self.client
                .post(&self.translate_url)
                .query(&query)
                .bearer_auth(jwt)
                .json(&body_items)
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
            if is_captcha_response(&headers, &body) {
                return Err(EngineError::CaptchaDetected);
            }
            if status == StatusCode::UNAUTHORIZED {
                return Err(EngineError::Unauthorized401);
            }
            return Err(classify_http_error(status, &headers, &body));
        }

        if is_captcha_response(&headers, &body) {
            return Err(EngineError::CaptchaDetected);
        }

        parse_bing_response(&body, items.len())
    }
}

impl TranslationProvider for BingProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::Bing
    }

    fn protection_style(&self) -> ProtectionStyle {
        ProtectionStyle::HtmlSpan
    }

    fn default_batch(&self) -> BatchConfig {
        BatchConfig {
            max_items: 25,
            max_chars: 5000,
        }
    }

    fn default_rate_limit(&self) -> RateLimitConfig {
        RateLimitConfig {
            max_concurrency: 2,
            requests_per_sec: 4.0,
            burst: 8,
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

            let jwt = self.get_jwt(&cancel).await?;
            match self
                .send_translate(items, source_lang, target_lang, &jwt, &cancel)
                .await
            {
                Ok(translations) => Ok(translations),
                // Mutex-guarded 1-shot JWT refresh on 401; a second 401 bubbles up to trip breaker.
                Err(EngineError::Unauthorized401) => {
                    let refreshed = self.refresh_jwt_after_401(&jwt, &cancel).await?;
                    self.send_translate(items, source_lang, target_lang, &refreshed, &cancel)
                        .await
                }
                Err(other) => Err(other),
            }
        })
    }
}

fn normalize_bing_lang(lang: &str) -> &str {
    let trimmed = lang.trim();
    if trimmed.eq_ignore_ascii_case("zh-cn")
        || trimmed.eq_ignore_ascii_case("zh_cn")
        || trimmed.eq_ignore_ascii_case("zh-sg")
        || trimmed.eq_ignore_ascii_case("zh_sg")
        || trimmed.eq_ignore_ascii_case("zh")
    {
        "zh-Hans"
    } else if trimmed.eq_ignore_ascii_case("zh-tw")
        || trimmed.eq_ignore_ascii_case("zh_tw")
        || trimmed.eq_ignore_ascii_case("zh-hk")
        || trimmed.eq_ignore_ascii_case("zh_hk")
        || trimmed.eq_ignore_ascii_case("zh-mo")
        || trimmed.eq_ignore_ascii_case("zh_mo")
    {
        "zh-Hant"
    } else {
        trimmed
    }
}

fn parse_bing_response(body: &str, expected_len: usize) -> Result<Vec<String>, EngineError> {
    let root: serde_json::Value = serde_json::from_str(body)
        .map_err(|err| EngineError::InvalidResponse(format!("invalid bing JSON: {err}")))?;

    let entries = root.as_array().ok_or_else(|| {
        EngineError::InvalidResponse("bing response root is not an array".to_owned())
    })?;

    if entries.len() != expected_len {
        return Err(EngineError::InvalidResponse(format!(
            "bing response length mismatch (expected {expected_len}, got {})",
            entries.len()
        )));
    }

    let mut out = Vec::with_capacity(expected_len);
    for entry in entries {
        let text = entry
            .get("translations")
            .and_then(serde_json::Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|obj| obj.get("text"))
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                EngineError::InvalidResponse("bing entry missing translations[0].text".to_owned())
            })?;
        out.push(text.to_owned());
    }
    Ok(out)
}

/// Extract JWT `exp` claim when present and subtract safety margin.
fn compute_jwt_ttl(token: &str) -> Duration {
    let Some(payload_b64) = token.split('.').nth(1) else {
        return DEFAULT_JWT_TTL;
    };
    let Some(payload_bytes) = decode_base64url(payload_b64) else {
        return DEFAULT_JWT_TTL;
    };
    let Ok(payload_json) = serde_json::from_slice::<serde_json::Value>(&payload_bytes) else {
        return DEFAULT_JWT_TTL;
    };
    let Some(exp_secs) = payload_json.get("exp").and_then(serde_json::Value::as_u64) else {
        return DEFAULT_JWT_TTL;
    };
    let Ok(now_secs) = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
    else {
        return DEFAULT_JWT_TTL;
    };
    let remaining = exp_secs.saturating_sub(now_secs);
    let adjusted = Duration::from_secs(remaining).saturating_sub(JWT_EXPIRY_MARGIN);
    if adjusted.is_zero() {
        // Avoid /translate/auth stampede when exp is close or clocks are slightly skewed.
        if remaining > 0 {
            Duration::from_secs(remaining).min(MIN_JWT_TTL)
        } else {
            Duration::from_secs(1)
        }
    } else {
        adjusted
    }
}

/// Minimal RFC 4648 base64url decoder (no padding required).
fn decode_base64url(input: &str) -> Option<Vec<u8>> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'-' | b'+' => Some(62),
            b'_' | b'/' => Some(63),
            _ => None,
        }
    }

    let clean = input.trim_end_matches('=').as_bytes();
    let mut out = Vec::with_capacity((clean.len() * 3) / 4);
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;

    for &byte in clean {
        let v = val(byte)?;
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            let shifted = u8::try_from((acc >> bits) & 0xFF).ok()?;
            out.push(shifted);
        }
    }
    Some(out)
}
