//! Translation provider trait, shared HTTP client builder, and CAPTCHA/status classification.

pub mod bing;
pub mod google1;
pub mod google2;
pub mod openai;

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::HeaderMap;
use reqwest::{Client, StatusCode};
use rstrans_protocol::config::{
    BatchConfig, NetworkConfig, ProviderConfig, ProviderType, RateLimitConfig,
};
use tokio_util::sync::CancellationToken;

use crate::circuit::parse_retry_after;
use crate::error::EngineError;
use crate::protect::ProtectionStyle;

/// Boxed `Send` future returned by [`TranslationProvider::translate_batch`].
pub type ProviderFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

const MAX_ERROR_BODY_CHARS: usize = 300;
pub(crate) const TRANSIENT_RETRY_DELAY: Duration = Duration::from_millis(200);

/// Mode controlling provider prompt behavior (primarily for LLM providers).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TranslateMode {
    /// Standard code comment, documentation, or prose translation.
    #[default]
    Standard,
    /// Concise English phrase translation optimized for identifier naming.
    VarName,
}

/// Dyn-safe trait implemented by each translation backend adapter.
pub trait TranslationProvider: Send + Sync + fmt::Debug {
    /// Unique configured instance ID.
    fn id(&self) -> &str;

    /// Backend protocol type.
    fn provider_type(&self) -> ProviderType;

    /// Placeholder encoding format expected by this backend.
    fn protection_style(&self) -> ProtectionStyle;

    /// Default batch sizing limits when not overridden in config.
    fn default_batch(&self) -> BatchConfig;

    /// Default bulkhead/token-bucket settings when not overridden in config.
    fn default_rate_limit(&self) -> RateLimitConfig;

    /// Translate a batch of already-protected strings from `source_lang` to `target_lang`.
    fn translate_batch<'a>(
        &'a self,
        items: &'a [String],
        source_lang: &'a str,
        target_lang: &'a str,
        glossary_prompt: Option<&'a str>,
        mode: TranslateMode,
        cancel: CancellationToken,
    ) -> ProviderFuture<'a, Result<Vec<String>, EngineError>>;
}

/// Build a `reqwest::Client` using `rustls`, optional HTTP/HTTPS/SOCKS5 proxy, and timeout.
pub fn build_http_client(proxy: Option<&str>, timeout_ms: u64) -> Result<Client, EngineError> {
    build_http_client_inner(proxy, timeout_ms, ProxyPolicy::SystemDefault)
}

#[derive(Clone, Copy)]
pub(crate) enum ProxyPolicy {
    SystemDefault,
    BypassForLocalhost,
}

pub(crate) fn build_http_client_for_url(
    target_url: &str,
    proxy: Option<&str>,
    timeout_ms: u64,
) -> Result<Client, EngineError> {
    let policy = if is_localhost_url(target_url) {
        ProxyPolicy::BypassForLocalhost
    } else {
        ProxyPolicy::SystemDefault
    };
    build_http_client_inner(proxy, timeout_ms, policy)
}

fn build_http_client_inner(
    proxy: Option<&str>,
    timeout_ms: u64,
    policy: ProxyPolicy,
) -> Result<Client, EngineError> {
    let mut builder = Client::builder()
        .user_agent(DEFAULT_USER_AGENT)
        .timeout(Duration::from_millis(timeout_ms.max(500)));

    if let Some(proxy_url) = proxy.map(str::trim).filter(|s| !s.is_empty()) {
        let reqwest_proxy = reqwest::Proxy::all(proxy_url).map_err(|err| {
            EngineError::Config(format!("invalid proxy URL {proxy_url:?}: {err}"))
        })?;
        builder = builder.proxy(reqwest_proxy);
    } else if matches!(policy, ProxyPolicy::BypassForLocalhost) {
        builder = builder.no_proxy();
    }

    builder
        .build()
        .map_err(|err| EngineError::Config(format!("failed to build HTTP client: {err}")))
}

/// Return whether `url` points at a loopback host (`localhost`, `127.0.0.1`, `::1`).
pub(crate) fn is_localhost_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    let without_scheme = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))
        .unwrap_or(&lower);
    let authority = without_scheme.split('/').next().unwrap_or_default();
    let host = if authority.starts_with('[') {
        authority
            .split(']')
            .next()
            .unwrap_or_default()
            .trim_start_matches('[')
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    matches!(host, "localhost" | "127.0.0.1" | "::1")
}

/// Construct a concrete [`TranslationProvider`] from runtime configuration.
pub fn build_provider(
    cfg: &ProviderConfig,
    network: &NetworkConfig,
) -> Result<Arc<dyn TranslationProvider>, EngineError> {
    let timeout_ms = cfg.timeout_ms.unwrap_or(network.timeout_ms);
    let proxy = network.proxy.as_deref();

    match cfg.r#type {
        ProviderType::Google2 => {
            let base = resolve_endpoint(cfg, google2::DEFAULT_BASE_URL);
            let api_key = resolve_optional_api_key(cfg);
            let provider =
                google2::Google2Provider::new(cfg.id.clone(), &base, api_key, proxy, timeout_ms)?;
            Ok(Arc::new(provider))
        }
        ProviderType::Google1 => {
            let base = resolve_endpoint(cfg, google1::DEFAULT_BASE_URL);
            let provider = google1::Google1Provider::new(cfg.id.clone(), &base, proxy, timeout_ms)?;
            Ok(Arc::new(provider))
        }
        ProviderType::Bing => {
            let provider = match cfg
                .base_url
                .as_deref()
                .or(cfg.mirror.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(raw) => {
                    let base = normalize_base_url(raw);
                    bing::BingProvider::with_urls(
                        cfg.id.clone(),
                        format!("{base}/translate/auth"),
                        format!("{base}/translate"),
                        proxy,
                        timeout_ms,
                    )?
                }
                None => bing::BingProvider::new(cfg.id.clone(), proxy, timeout_ms)?,
            };
            Ok(Arc::new(provider))
        }
        ProviderType::OpenaiCompatible => {
            let provider = openai::OpenAiProvider::from_config(cfg, proxy, timeout_ms)?;
            Ok(Arc::new(provider))
        }
    }
}

/// Compute a deterministic fingerprint of connection/auth fields for config-update diffing.
///
/// If this fingerprint changes across `update_config`, the engine rebuilds the provider
/// client and resets its circuit breaker.
pub fn provider_config_fingerprint(cfg: &ProviderConfig, network: &NetworkConfig) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(format!("{:?}", cfg.r#type).as_bytes());
    hasher.update(b"\0");
    hasher.update(cfg.mirror.as_deref().unwrap_or_default().as_bytes());
    hasher.update(b"\0");
    hasher.update(cfg.base_url.as_deref().unwrap_or_default().as_bytes());
    hasher.update(b"\0");
    hasher.update(cfg.model.as_deref().unwrap_or_default().as_bytes());
    hasher.update(b"\0");
    hasher.update(cfg.api_key.as_deref().unwrap_or_default().as_bytes());
    hasher.update(b"\0");
    hasher.update(cfg.api_key_env.as_deref().unwrap_or_default().as_bytes());
    hasher.update(b"\0");
    hasher.update(network.proxy.as_deref().unwrap_or_default().as_bytes());
    hasher.finalize().to_hex().to_string()
}

/// Resolve optional API key from `cfg.api_key` or the environment variable in `cfg.api_key_env`.
pub(crate) fn resolve_optional_api_key(cfg: &ProviderConfig) -> Option<String> {
    if let Some(key) = cfg
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(key.to_owned());
    }
    if let Some(env_name) = cfg
        .api_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && let Ok(val) = std::env::var(env_name)
    {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    None
}

/// Resolve base URL preference: `base_url` -> `mirror` -> `default`.
pub(crate) fn resolve_endpoint(cfg: &ProviderConfig, default: &str) -> String {
    cfg.base_url
        .as_deref()
        .or(cfg.mirror.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| default.to_owned(), normalize_base_url)
}

/// Normalize a base URL or bare mirror hostname, ensuring a scheme and removing trailing `/`.
pub(crate) fn normalize_base_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_owned()
    } else {
        format!("https://{trimmed}")
    }
}

/// Detect Google/Bing CAPTCHA or unusual-traffic challenge HTML pages, even on HTTP 200.
pub fn detect_captcha_html(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    let looks_like_html = lower.contains("<html")
        || lower.contains("<!doctype")
        || lower.contains("<form")
        || lower.contains("<title")
        || lower.contains("<div");

    if !looks_like_html {
        return lower.contains("google.com/sorry") || lower.contains("/sorry/index");
    }

    lower.contains("/sorry/")
        || lower.contains("unusual traffic")
        || lower.contains("recaptcha")
        || lower.contains("g-recaptcha")
        || lower.contains("captcha-form")
        || lower.contains("captcha")
        || lower.contains("our systems have detected")
}

/// Classify a non-success HTTP response into the appropriate [`EngineError`].
pub(crate) fn classify_http_error(
    status: StatusCode,
    headers: &HeaderMap,
    body: &str,
) -> EngineError {
    if detect_captcha_html(body) {
        return EngineError::CaptchaDetected;
    }
    match status {
        StatusCode::TOO_MANY_REQUESTS => {
            let retry_after = headers
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_retry_after);
            EngineError::RateLimited429 { retry_after }
        }
        StatusCode::FORBIDDEN => EngineError::QuotaForbidden403,
        StatusCode::UNAUTHORIZED => EngineError::Unauthorized401,
        other => EngineError::HttpStatus {
            status: other.as_u16(),
            body: truncate_body(body),
        },
    }
}

pub(crate) fn map_reqwest_error(err: &reqwest::Error) -> EngineError {
    if err.is_timeout() {
        EngineError::Timeout
    } else {
        EngineError::Network(err.to_string())
    }
}

pub(crate) fn truncate_body(body: &str) -> String {
    let mut chars = body.chars();
    let truncated: String = chars.by_ref().take(MAX_ERROR_BODY_CHARS).collect();
    if chars.next().is_some() {
        format!("{truncated}...")
    } else {
        truncated
    }
}
