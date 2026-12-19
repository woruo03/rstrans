//! Microsoft Bing Translator provider adapter.
//!
//! Uses the live Bing Web Translator (`www.bing.com/translator` + `/ttranslatev3`) flow by
//! default because Microsoft retired `https://edge.microsoft.com/translate/auth` (HTTP 404).
//! Custom non-Bing `baseUrl` / `mirror` proxies can still use the legacy Edge JWT protocol
//! via [`BingProvider::with_urls`].

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use regex::Regex;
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

/// Default Bing Web Translator page URL used to obtain `IG`/`IID`/abuse-prevention tokens.
pub const DEFAULT_WEB_TRANSLATOR_URL: &str = "https://www.bing.com/translator";
/// Legacy Edge Bing JWT auth endpoint (retired by Microsoft with HTTP 404; kept for custom proxies).
pub const DEFAULT_AUTH_URL: &str = "https://edge.microsoft.com/translate/auth";
/// Legacy Edge Bing translation endpoint (kept for custom proxies / tests).
pub const DEFAULT_TRANSLATE_URL: &str =
    "https://api-edge.cognitive.microsofttranslator.com/translate";

const DEFAULT_JWT_TTL: Duration = Duration::from_secs(300);
const DEFAULT_WEB_TOKEN_TTL: Duration = Duration::from_secs(3000);
const JWT_EXPIRY_MARGIN: Duration = Duration::from_secs(60);
const MIN_JWT_TTL: Duration = Duration::from_secs(5);
const DEFAULT_BING_IID: &str = "translator.5028";

static RE_BING_IG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"IG:"([A-Za-z0-9]+)""#).expect("valid bing IG regex"));
static RE_BING_IID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"data-iid="([^"]+)""#).expect("valid bing IID regex"));
static RE_BING_ABUSE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"params_AbusePreventionHelper\s*=\s*\[(\d+),\s*"([^"]+)",\s*(\d+)\]"#)
        .expect("valid bing abuse helper regex")
});

#[derive(Debug, Clone)]
struct CachedJwt {
    token: String,
    expires_at: Instant,
}

#[derive(Debug, Clone)]
struct CachedWebAuth {
    origin: String,
    ig: String,
    iid: String,
    key: String,
    token: String,
    expires_at: Instant,
}

#[derive(Debug)]
enum BingBackend {
    WebV3 {
        translator_url: String,
        auth_cache: Arc<Mutex<Option<CachedWebAuth>>>,
        seq: AtomicU64,
    },
    EdgeJwt {
        auth_url: String,
        translate_url: String,
        jwt_cache: Arc<Mutex<Option<CachedJwt>>>,
    },
}

#[derive(Serialize)]
struct BingItem<'a> {
    #[serde(rename = "Text")]
    text: &'a str,
}

/// Microsoft Bing Translator backend supporting Bing Web `ttranslatev3` (default)
/// and legacy Edge JWT proxies.
#[derive(Debug)]
pub struct BingProvider {
    id: String,
    client: Client,
    backend: BingBackend,
}

impl BingProvider {
    /// Construct a [`BingProvider`] using the live Bing Web Translator (`ttranslatev3`) endpoint.
    pub fn new(id: String, proxy: Option<&str>, timeout_ms: u64) -> Result<Self, EngineError> {
        Self::with_web_url(id, DEFAULT_WEB_TRANSLATOR_URL.to_owned(), proxy, timeout_ms)
    }

    /// Construct a [`BingProvider`] using the Bing Web Translator (`ttranslatev3`) protocol
    /// against an explicit translator page URL (e.g. `https://cn.bing.com/translator` or a mock).
    pub fn with_web_url(
        id: String,
        translator_url: String,
        proxy: Option<&str>,
        timeout_ms: u64,
    ) -> Result<Self, EngineError> {
        let client = build_http_client_for_url(&translator_url, proxy, timeout_ms)?;
        Ok(Self {
            id,
            client,
            backend: BingBackend::WebV3 {
                translator_url,
                auth_cache: Arc::new(Mutex::new(None)),
                seq: AtomicU64::new(1),
            },
        })
    }

    /// Construct a [`BingProvider`] with explicit legacy Edge JWT auth and translate URLs
    /// (for custom proxies and unit tests).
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
            client,
            backend: BingBackend::EdgeJwt {
                auth_url,
                translate_url,
                jwt_cache: Arc::new(Mutex::new(None)),
            },
        })
    }

    async fn get_web_auth(
        &self,
        translator_url: &str,
        auth_cache: &Mutex<Option<CachedWebAuth>>,
        cancel: &CancellationToken,
    ) -> Result<CachedWebAuth, EngineError> {
        let mut guard = auth_cache.lock().await;
        if let Some(cached) = guard.as_ref()
            && Instant::now() < cached.expires_at
        {
            return Ok(cached.clone());
        }
        let fresh = self.fetch_web_auth_locked(translator_url, cancel).await?;
        *guard = Some(fresh.clone());
        Ok(fresh)
    }

    async fn refresh_web_auth_after_401(
        &self,
        translator_url: &str,
        auth_cache: &Mutex<Option<CachedWebAuth>>,
        stale_token: &str,
        cancel: &CancellationToken,
    ) -> Result<CachedWebAuth, EngineError> {
        let mut guard = auth_cache.lock().await;
        if let Some(cached) = guard.as_ref()
            && cached.token != stale_token
            && Instant::now() < cached.expires_at
        {
            return Ok(cached.clone());
        }
        let fresh = self.fetch_web_auth_locked(translator_url, cancel).await?;
        *guard = Some(fresh.clone());
        Ok(fresh)
    }

    async fn fetch_web_auth_locked(
        &self,
        translator_url: &str,
        cancel: &CancellationToken,
    ) -> Result<CachedWebAuth, EngineError> {
        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(EngineError::Cancelled),
            res = self.client
                .get(translator_url)
                .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
                .send() => res.map_err(|err| map_reqwest_error(&err))?,
        };

        let status = response.status();
        let headers = response.headers().clone();
        let final_url = response.url().clone();
        let body = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(EngineError::Cancelled),
            res = response.text() => res.map_err(|err| map_reqwest_error(&err))?,
        };

        if !status.is_success() {
            return Err(classify_http_error(status, &headers, &body));
        }

        let origin = url_origin(&final_url).ok_or_else(|| {
            EngineError::InvalidResponse(format!(
                "bing translator redirect URL missing origin: {final_url}"
            ))
        })?;

        let (ig, iid, key, token, ttl) = parse_bing_web_auth(&body)?;
        Ok(CachedWebAuth {
            origin,
            ig,
            iid,
            key,
            token,
            expires_at: Instant::now() + ttl,
        })
    }

    async fn send_web_translate(
        &self,
        text: &str,
        source_lang: &str,
        target_lang: &str,
        auth: &CachedWebAuth,
        seq: &AtomicU64,
        cancel: &CancellationToken,
    ) -> Result<String, EngineError> {
        let call_idx = seq.fetch_add(1, Ordering::Relaxed);
        let endpoint = format!("{}/ttranslatev3", auth.origin);
        let iid_param = format!("{}.{call_idx}", auth.iid);
        let referer = format!("{}/translator", auth.origin);

        let trimmed_src = source_lang.trim();
        let from_lang = if trimmed_src.is_empty() || trimmed_src.eq_ignore_ascii_case("auto") {
            "auto-detect"
        } else {
            normalize_bing_lang(trimmed_src)
        };
        let to_lang = normalize_bing_lang(target_lang);

        let form_body = encode_form_urlencoded(&[
            ("fromLang", from_lang),
            ("text", text),
            ("to", to_lang),
            ("token", auth.token.as_str()),
            ("key", auth.key.as_str()),
            ("tryFetchingGenderDebiasedTranslations", "true"),
        ]);

        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(EngineError::Cancelled),
            res = self.client
                .post(&endpoint)
                .query(&[
                    ("isVertical", "1"),
                    ("IG", auth.ig.as_str()),
                    ("IID", iid_param.as_str()),
                ])
                .header(
                    reqwest::header::CONTENT_TYPE,
                    "application/x-www-form-urlencoded",
                )
                .header(reqwest::header::REFERER, &referer)
                .header(reqwest::header::ORIGIN, &auth.origin)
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

        parse_bing_web_response(&body)
    }

    async fn get_jwt(
        &self,
        auth_url: &str,
        jwt_cache: &Mutex<Option<CachedJwt>>,
        cancel: &CancellationToken,
    ) -> Result<String, EngineError> {
        let mut guard = jwt_cache.lock().await;
        if let Some(cached) = guard.as_ref()
            && Instant::now() < cached.expires_at
        {
            return Ok(cached.token.clone());
        }
        let fresh = self.fetch_jwt_locked(auth_url, cancel).await?;
        *guard = Some(fresh.clone());
        Ok(fresh.token)
    }

    /// Refresh JWT strictly once if the cached token still equals `stale_token`.
    async fn refresh_jwt_after_401(
        &self,
        auth_url: &str,
        jwt_cache: &Mutex<Option<CachedJwt>>,
        stale_token: &str,
        cancel: &CancellationToken,
    ) -> Result<String, EngineError> {
        let mut guard = jwt_cache.lock().await;
        if let Some(cached) = guard.as_ref()
            && cached.token != stale_token
            && Instant::now() < cached.expires_at
        {
            // Another concurrent caller already refreshed the token.
            return Ok(cached.token.clone());
        }
        let fresh = self.fetch_jwt_locked(auth_url, cancel).await?;
        *guard = Some(fresh.clone());
        Ok(fresh.token)
    }

    async fn fetch_jwt_locked(
        &self,
        auth_url: &str,
        cancel: &CancellationToken,
    ) -> Result<CachedJwt, EngineError> {
        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(EngineError::Cancelled),
            res = self.client.get(auth_url).send() => res.map_err(|err| map_reqwest_error(&err))?,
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

    async fn send_edge_translate(
        &self,
        translate_url: &str,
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
                .post(translate_url)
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
        match self.backend {
            BingBackend::WebV3 { .. } => ProtectionStyle::OpaqueToken,
            BingBackend::EdgeJwt { .. } => ProtectionStyle::HtmlSpan,
        }
    }

    fn default_batch(&self) -> BatchConfig {
        match self.backend {
            BingBackend::WebV3 { .. } => BatchConfig {
                max_items: 1,
                max_chars: 1000,
            },
            BingBackend::EdgeJwt { .. } => BatchConfig {
                max_items: 25,
                max_chars: 5000,
            },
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

            match &self.backend {
                BingBackend::WebV3 {
                    translator_url,
                    auth_cache,
                    seq,
                } => {
                    let mut auth = self
                        .get_web_auth(translator_url, auth_cache, &cancel)
                        .await?;
                    let mut results = Vec::with_capacity(items.len());
                    for item in items {
                        match self
                            .send_web_translate(item, source_lang, target_lang, &auth, seq, &cancel)
                            .await
                        {
                            Ok(translated) => results.push(translated),
                            Err(EngineError::Unauthorized401) => {
                                auth = self
                                    .refresh_web_auth_after_401(
                                        translator_url,
                                        auth_cache,
                                        &auth.token,
                                        &cancel,
                                    )
                                    .await?;
                                let translated = self
                                    .send_web_translate(
                                        item,
                                        source_lang,
                                        target_lang,
                                        &auth,
                                        seq,
                                        &cancel,
                                    )
                                    .await?;
                                results.push(translated);
                            }
                            Err(other) => return Err(other),
                        }
                    }
                    Ok(results)
                }
                BingBackend::EdgeJwt {
                    auth_url,
                    translate_url,
                    jwt_cache,
                } => {
                    let jwt = self.get_jwt(auth_url, jwt_cache, &cancel).await?;
                    match self
                        .send_edge_translate(
                            translate_url,
                            items,
                            source_lang,
                            target_lang,
                            &jwt,
                            &cancel,
                        )
                        .await
                    {
                        Ok(translations) => Ok(translations),
                        // Mutex-guarded 1-shot JWT refresh on 401; a second 401 bubbles up to trip breaker.
                        Err(EngineError::Unauthorized401) => {
                            let refreshed = self
                                .refresh_jwt_after_401(auth_url, jwt_cache, &jwt, &cancel)
                                .await?;
                            self.send_edge_translate(
                                translate_url,
                                items,
                                source_lang,
                                target_lang,
                                &refreshed,
                                &cancel,
                            )
                            .await
                        }
                        Err(other) => Err(other),
                    }
                }
            }
        })
    }
}

fn url_origin(url: &reqwest::Url) -> Option<String> {
    let host = url.host_str()?;
    let scheme = url.scheme();
    match url.port() {
        Some(port) => Some(format!("{scheme}://{host}:{port}")),
        None => Some(format!("{scheme}://{host}")),
    }
}

fn parse_bing_web_auth(
    html: &str,
) -> Result<(String, String, String, String, Duration), EngineError> {
    let ig = RE_BING_IG
        .captures(html)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_owned())
        .ok_or_else(|| {
            EngineError::InvalidResponse("bing translator page missing IG token".to_owned())
        })?;

    let iid = RE_BING_IID
        .captures(html)
        .and_then(|c| c.get(1))
        .map_or_else(|| DEFAULT_BING_IID.to_owned(), |m| m.as_str().to_owned());

    let abuse = RE_BING_ABUSE.captures(html).ok_or_else(|| {
        EngineError::InvalidResponse(
            "bing translator page missing params_AbusePreventionHelper".to_owned(),
        )
    })?;

    let key = abuse
        .get(1)
        .map(|m| m.as_str().to_owned())
        .unwrap_or_default();
    let token = abuse
        .get(2)
        .map(|m| m.as_str().to_owned())
        .unwrap_or_default();
    let expiry_ms = abuse
        .get(3)
        .and_then(|m| m.as_str().parse::<u64>().ok())
        .unwrap_or(0);

    if key.is_empty() || token.is_empty() {
        return Err(EngineError::InvalidResponse(
            "bing translator page returned empty abuse prevention key/token".to_owned(),
        ));
    }

    let ttl = if expiry_ms == 0 {
        DEFAULT_WEB_TOKEN_TTL
    } else {
        let raw_secs = expiry_ms / 1000;
        let adjusted = Duration::from_secs(raw_secs).saturating_sub(JWT_EXPIRY_MARGIN);
        if adjusted < MIN_JWT_TTL {
            MIN_JWT_TTL
        } else {
            adjusted
        }
    };

    Ok((ig, iid, key, token, ttl))
}

fn parse_bing_web_response(body: &str) -> Result<String, EngineError> {
    let root: serde_json::Value = serde_json::from_str(body)
        .map_err(|err| EngineError::InvalidResponse(format!("invalid bing JSON: {err}")))?;

    if let Some(obj) = root.as_object() {
        if obj
            .get("ShowCaptcha")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            return Err(EngineError::CaptchaDetected);
        }
        if let Some(code) = obj.get("statusCode").and_then(serde_json::Value::as_u64) {
            return match code {
                400 | 401 | 403 => Err(EngineError::Unauthorized401),
                429 => Err(EngineError::RateLimited429 { retry_after: None }),
                other => Err(EngineError::InvalidResponse(format!(
                    "bing ttranslatev3 error statusCode {other}"
                ))),
            };
        }
        return Err(EngineError::InvalidResponse(
            "bing ttranslatev3 returned unexpected object response".to_owned(),
        ));
    }

    let mut translated = parse_bing_response(body, 1)?;
    translated.pop().ok_or_else(|| {
        EngineError::InvalidResponse("bing ttranslatev3 returned empty array".to_owned())
    })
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

fn encode_form_urlencoded(pairs: &[(&str, &str)]) -> String {
    let mut out = String::new();
    for (idx, (k, v)) in pairs.iter().enumerate() {
        if idx > 0 {
            out.push('&');
        }
        push_form_component(&mut out, k);
        out.push('=');
        push_form_component(&mut out, v);
    }
    out
}

fn push_form_component(out: &mut String, input: &str) {
    use std::fmt::Write as _;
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
}
