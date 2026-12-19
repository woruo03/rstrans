//! Error types and circuit-trip classification for `rstrans-engine`.

use std::time::Duration;

use thiserror::Error;

/// Reason why a provider's circuit breaker recorded a failure or tripped open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TripReason {
    /// Upstream responded with HTTP 429 Too Many Requests.
    RateLimited429,
    /// Upstream returned a CAPTCHA or unusual-traffic HTML challenge.
    CaptchaDetected,
    /// Upstream responded with HTTP 403 Forbidden (or unrecoverable 401 after refresh).
    QuotaForbidden403,
    /// Transient failures accumulated past `failure_threshold`.
    ConsecutiveFailures,
}

impl TripReason {
    /// Return whether this failure reason trips the circuit open immediately with 0 retries.
    pub fn trips_immediately(self) -> bool {
        matches!(
            self,
            Self::RateLimited429 | Self::CaptchaDetected | Self::QuotaForbidden403
        )
    }
}

/// Errors produced by the translation engine and its provider adapters.
#[derive(Debug, Clone, Error)]
pub enum EngineError {
    /// Provider returned HTTP 429 Too Many Requests.
    #[error("rate limited (HTTP 429){}", retry_after.map_or_else(String::new, |d| format!(", retry after {}s", ceil_secs(d))))]
    RateLimited429 {
        /// Optional server-supplied `Retry-After` duration.
        retry_after: Option<Duration>,
    },
    /// Provider returned a CAPTCHA or unusual-traffic challenge page.
    #[error("CAPTCHA or unusual-traffic challenge detected")]
    CaptchaDetected,
    /// Provider returned HTTP 403 Forbidden (quota exhausted or blocked).
    #[error("quota exceeded or access forbidden (HTTP 403)")]
    QuotaForbidden403,
    /// Provider returned HTTP 401 Unauthorized (after any provider-level token refresh).
    #[error("unauthorized (HTTP 401)")]
    Unauthorized401,
    /// Provider returned an unexpected HTTP status code.
    #[error("HTTP status {status}: {body}")]
    HttpStatus {
        /// HTTP status code.
        status: u16,
        /// Truncated response body for diagnostics.
        body: String,
    },
    /// Transport or network layer failure.
    #[error("network error: {0}")]
    Network(String),
    /// Request timed out before completion.
    #[error("request timed out")]
    Timeout,
    /// Provider response payload could not be parsed or had mismatched item count.
    #[error("invalid provider response: {0}")]
    InvalidResponse(String),
    /// Targeted provider's circuit breaker is open or its single half-open probe is busy.
    #[error("circuit breaker open for provider {provider_id:?}, retry after {retry_after_secs}s")]
    CircuitOpen {
        /// Provider instance ID.
        provider_id: String,
        /// Seconds remaining until the next probe attempt.
        retry_after_secs: u64,
    },
    /// Every enabled provider is currently cooling down or returned a rate-limit error.
    #[error(
        "all enabled providers are rate limited or cooling down, next retry in {next_retry_after_secs}s"
    )]
    AllProvidersRateLimited {
        /// Shortest wait time in seconds across all enabled providers.
        next_retry_after_secs: u64,
    },
    /// No enabled providers are configured in runtime settings.
    #[error("no enabled translation providers configured")]
    NoProvidersConfigured,
    /// Operation was cancelled via a `CancellationToken`.
    #[error("translation cancelled")]
    Cancelled,
    /// Invalid provider or engine configuration.
    #[error("configuration error: {0}")]
    Config(String),
    /// Cache/store read or write error.
    #[error("store error: {0}")]
    Store(String),
}

impl EngineError {
    /// Return whether a short local retry is safe for this error.
    ///
    /// Rate limits (429), CAPTCHAs, quota blocks (403), auth failures (401),
    /// circuit-open errors, cancellation, and config errors are never retried.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::HttpStatus { status, .. } => *status >= 500 && !matches!(*status, 501 | 505),
            Self::Network(_) | Self::Timeout => true,
            Self::RateLimited429 { .. }
            | Self::CaptchaDetected
            | Self::QuotaForbidden403
            | Self::Unauthorized401
            | Self::InvalidResponse(_)
            | Self::CircuitOpen { .. }
            | Self::AllProvidersRateLimited { .. }
            | Self::NoProvidersConfigured
            | Self::Cancelled
            | Self::Config(_)
            | Self::Store(_) => false,
        }
    }

    /// Map this error to the [`TripReason`] that should be recorded on a circuit breaker,
    /// or `None` for caller-side or per-request client errors (4xx except 401/403/408/429,
    /// cancellation, config, store, circuit already open).
    ///
    /// Note: `Unauthorized401` is only surfaced by providers after any internal token refresh
    /// (e.g. Bing's 1-shot JWT refresh) has already failed, so it maps to immediate trip
    /// via [`TripReason::QuotaForbidden403`].
    pub fn trips_circuit(&self) -> Option<TripReason> {
        match self {
            Self::RateLimited429 { .. } => Some(TripReason::RateLimited429),
            Self::CaptchaDetected => Some(TripReason::CaptchaDetected),
            Self::QuotaForbidden403 | Self::Unauthorized401 => Some(TripReason::QuotaForbidden403),
            Self::HttpStatus { status, .. } if *status >= 500 || *status == 408 => {
                Some(TripReason::ConsecutiveFailures)
            }
            Self::Network(_) | Self::Timeout | Self::InvalidResponse(_) => {
                Some(TripReason::ConsecutiveFailures)
            }
            Self::HttpStatus { .. }
            | Self::CircuitOpen { .. }
            | Self::AllProvidersRateLimited { .. }
            | Self::NoProvidersConfigured
            | Self::Cancelled
            | Self::Config(_)
            | Self::Store(_) => None,
        }
    }

    /// Return the server-suggested retry delay, if present on this error.
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::RateLimited429 { retry_after } => *retry_after,
            Self::CircuitOpen {
                retry_after_secs, ..
            } => Some(Duration::from_secs(*retry_after_secs)),
            Self::AllProvidersRateLimited {
                next_retry_after_secs,
            } => Some(Duration::from_secs(*next_retry_after_secs)),
            _ => None,
        }
    }
}

pub(crate) fn ceil_secs(duration: Duration) -> u64 {
    if duration.subsec_nanos() > 0 {
        duration.as_secs().saturating_add(1)
    } else {
        duration.as_secs()
    }
}
