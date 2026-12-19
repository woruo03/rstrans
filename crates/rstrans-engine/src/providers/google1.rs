//! Google Translate legacy v1 (`translate_a/single`) provider adapter with
//! automatic `client=at` (POST) and `clients5.google.com/translate_a/t` fallbacks on CAPTCHA/429.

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

/// Fallback base URL (`dict-chrome-ex`) used when `gtx` and `at` hit CAPTCHA/429.
pub const DEFAULT_FALLBACK_BASE_URL: &str = "https://clients5.google.com";

const ANDROID_TRANSLATE_UA: &str =
    "AndroidTranslate/5.3.0.RC02.130475354-53000263 5.1 phone TRANSLATE_OPM5_TEST_1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AtFallback {
    Enabled,
    Disabled,
}

/// Google Translate legacy `GET /translate_a/single` backend.
#[derive(Debug)]
pub struct Google1Provider {
    id: String,
    endpoint: String,
    fallback_endpoint: Option<String>,
    at_fallback: AtFallback,
    client: Client,
}

impl Google1Provider {
    /// Construct a new [`Google1Provider`] targeting `{base_url}/translate_a/single`.
    ///
    /// When `base_url` matches [`DEFAULT_BASE_URL`], automatic fallbacks to
    /// `POST /translate_a/single?client=at&dt=t&dj=1` and
    /// `https://clients5.google.com/translate_a/t?client=dict-chrome-ex` are enabled
    /// in case the primary `gtx` endpoint returns a CAPTCHA or 429 on shared/proxy IPs.
    pub fn new(
        id: String,
        base_url: &str,
        proxy: Option<&str>,
        timeout_ms: u64,
    ) -> Result<Self, EngineError> {
        let normalized = normalize_base_url(base_url);
        let is_default = normalized.eq_ignore_ascii_case(DEFAULT_BASE_URL);
        let fallback_base = is_default.then_some(DEFAULT_FALLBACK_BASE_URL);
        let at_fallback = if is_default {
            AtFallback::Enabled
        } else {
            AtFallback::Disabled
        };
        Self::with_options(
            id,
            &normalized,
            fallback_base,
            at_fallback,
            proxy,
            timeout_ms,
        )
    }

    /// Construct a [`Google1Provider`] with an explicit optional `clients5` fallback base URL.
    pub fn with_fallback(
        id: String,
        base_url: &str,
        fallback_base_url: Option<&str>,
        proxy: Option<&str>,
        timeout_ms: u64,
    ) -> Result<Self, EngineError> {
        Self::with_options(
            id,
            base_url,
            fallback_base_url,
            AtFallback::Disabled,
            proxy,
            timeout_ms,
        )
    }

    fn with_options(
        id: String,
        base_url: &str,
        fallback_base_url: Option<&str>,
        at_fallback: AtFallback,
        proxy: Option<&str>,
        timeout_ms: u64,
    ) -> Result<Self, EngineError> {
        let endpoint = format!("{}/translate_a/single", normalize_base_url(base_url));
        let fallback_endpoint = fallback_base_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|b| format!("{}/translate_a/t", normalize_base_url(b)));
        let client = build_http_client_for_url(&endpoint, proxy, timeout_ms)?;
        Ok(Self {
            id,
            endpoint,
            fallback_endpoint,
            at_fallback,
            client,
        })
    }

    async fn translate_via_gtx(
        &self,
        text: &str,
        src: &str,
        target_lang: &str,
        cancel: &CancellationToken,
    ) -> Result<String, EngineError> {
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

    async fn translate_via_at(
        &self,
        text: &str,
        src: &str,
        target_lang: &str,
        cancel: &CancellationToken,
    ) -> Result<String, EngineError> {
        let form_body = format!("q={}", encode_query_component(text));
        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(EngineError::Cancelled),
            res = self.client
                .post(&self.endpoint)
                .query(&[
                    ("client", "at"),
                    ("sl", src),
                    ("tl", target_lang),
                    ("dt", "t"),
                    ("dj", "1"),
                ])
                .header(reqwest::header::USER_AGENT, ANDROID_TRANSLATE_UA)
                .header(
                    reqwest::header::CONTENT_TYPE,
                    "application/x-www-form-urlencoded",
                )
                .body(form_body)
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

        parse_google1_dj_response(&body)
    }

    async fn translate_via_clients5(
        &self,
        fallback_url: &str,
        text: &str,
        src: &str,
        target_lang: &str,
        cancel: &CancellationToken,
    ) -> Result<String, EngineError> {
        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(EngineError::Cancelled),
            res = self.client
                .get(fallback_url)
                .query(&[
                    ("client", "dict-chrome-ex"),
                    ("sl", src),
                    ("tl", target_lang),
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

        parse_clients5_response(&body)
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

        let first_err = match self.translate_via_gtx(text, src, target_lang, cancel).await {
            Ok(translated) => return Ok(translated),
            Err(
                err @ (EngineError::CaptchaDetected
                | EngineError::RateLimited429 { .. }
                | EngineError::QuotaForbidden403),
            ) => err,
            Err(err) => return Err(err),
        };

        if self.at_fallback == AtFallback::Enabled {
            tracing::debug!(
                provider = %self.id,
                error = %first_err,
                "google1 gtx blocked; trying client=at POST fallback"
            );
            match self.translate_via_at(text, src, target_lang, cancel).await {
                Ok(translated) => return Ok(translated),
                Err(
                    EngineError::CaptchaDetected
                    | EngineError::RateLimited429 { .. }
                    | EngineError::QuotaForbidden403,
                ) => {}
                Err(err) => return Err(err),
            }
        }

        if let Some(fallback_url) = self.fallback_endpoint.as_deref() {
            tracing::debug!(
                provider = %self.id,
                error = %first_err,
                "google1 falling back to clients5 dict-chrome-ex"
            );
            self.translate_via_clients5(fallback_url, text, src, target_lang, cancel)
                .await
        } else {
            Err(first_err)
        }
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

/// Parse `POST /translate_a/single?client=at&dt=t&dj=1` JSON object responses:
/// `{"sentences":[{"trans":"你好世界","orig":"Hello world"}]}`.
fn parse_google1_dj_response(body: &str) -> Result<String, EngineError> {
    let root: serde_json::Value = serde_json::from_str(body)
        .map_err(|err| EngineError::InvalidResponse(format!("invalid google1 dj JSON: {err}")))?;

    let sentences = root
        .get("sentences")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| {
            EngineError::InvalidResponse("google1 dj response missing sentences array".to_owned())
        })?;

    let mut out = String::new();
    for sentence in sentences {
        if let Some(trans) = sentence.get("trans").and_then(serde_json::Value::as_str) {
            out.push_str(trans);
        }
    }
    if !sentences.is_empty() && out.is_empty() {
        return Err(EngineError::InvalidResponse(
            "google1 dj response contained no translated sentences".to_owned(),
        ));
    }
    Ok(out)
}

/// Parse `clients5.google.com/translate_a/t?client=dict-chrome-ex` responses:
/// - explicit `sl`: `["translated"]`
/// - `sl=auto`: `[["translated", "detected_lang"]]`
fn parse_clients5_response(body: &str) -> Result<String, EngineError> {
    let root: serde_json::Value = serde_json::from_str(body).map_err(|err| {
        EngineError::InvalidResponse(format!("invalid google1 clients5 JSON: {err}"))
    })?;

    let entries = root.as_array().ok_or_else(|| {
        EngineError::InvalidResponse("google1 clients5 response root is not an array".to_owned())
    })?;

    let mut out = String::new();
    for entry in entries {
        if let Some(s) = entry.as_str() {
            out.push_str(s);
        } else if let Some(s) = entry
            .as_array()
            .and_then(|arr| arr.first())
            .and_then(serde_json::Value::as_str)
        {
            out.push_str(s);
        }
    }
    if !entries.is_empty() && out.is_empty() {
        return Err(EngineError::InvalidResponse(
            "google1 clients5 response contained no translated text".to_owned(),
        ));
    }
    Ok(out)
}

fn encode_query_component(input: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => {
                out.push(char::from(b));
            }
            b' ' => out.push('+'),
            _ => {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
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
