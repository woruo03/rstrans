//! Per-provider bulkhead semaphore and cancellable token-bucket rate limiter.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rstrans_protocol::config::RateLimitConfig;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::error::EngineError;

#[derive(Debug)]
struct BucketState {
    tokens: f64,
    last_refill: Instant,
    refill_per_sec: f64,
    burst: f64,
}

impl BucketState {
    fn new(config: &RateLimitConfig) -> Self {
        let burst = f64::from(config.burst.max(1));
        let refill_per_sec = config.requests_per_sec.max(0.05);
        Self {
            tokens: burst,
            last_refill: Instant::now(),
            refill_per_sec,
            burst,
        }
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now
            .saturating_duration_since(self.last_refill)
            .as_secs_f64();
        if elapsed > 0.0 {
            self.tokens = (self.tokens + elapsed * self.refill_per_sec).min(self.burst);
            self.last_refill = now;
        }
    }
}

/// RAII permit holding one bulkhead concurrency slot until dropped.
#[derive(Debug)]
pub struct RateLimitPermit {
    _concurrency_permit: OwnedSemaphorePermit,
}

/// Combined bulkhead semaphore and token bucket enforcing per-provider pacing.
#[derive(Debug, Clone)]
pub struct RateLimiter {
    semaphore: Arc<Semaphore>,
    bucket: Arc<Mutex<BucketState>>,
}

impl RateLimiter {
    /// Construct a new [`RateLimiter`] from `config`.
    pub fn new(config: &RateLimitConfig) -> Self {
        let max_concurrency = config.max_concurrency.max(1);
        Self {
            semaphore: Arc::new(Semaphore::new(max_concurrency)),
            bucket: Arc::new(Mutex::new(BucketState::new(config))),
        }
    }

    /// Acquire both a concurrency slot and a token-bucket token, aborting immediately if
    /// `cancel` is triggered.
    pub async fn acquire(
        &self,
        cancel: &CancellationToken,
    ) -> Result<RateLimitPermit, EngineError> {
        let concurrency_permit = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(EngineError::Cancelled),
            res = Arc::clone(&self.semaphore).acquire_owned() => {
                res.map_err(|_| EngineError::Cancelled)?
            }
        };

        loop {
            let wait_duration = {
                let mut state = self
                    .bucket
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.refill(Instant::now());
                if state.tokens >= 1.0 {
                    state.tokens -= 1.0;
                    None
                } else {
                    let deficit = 1.0 - state.tokens;
                    let secs = (deficit / state.refill_per_sec).max(0.005);
                    Some(Duration::from_secs_f64(secs))
                }
            };

            match wait_duration {
                None => {
                    return Ok(RateLimitPermit {
                        _concurrency_permit: concurrency_permit,
                    });
                }
                Some(wait) => {
                    tokio::select! {
                        biased;
                        () = cancel.cancelled() => return Err(EngineError::Cancelled),
                        () = tokio::time::sleep(wait) => {}
                    }
                }
            }
        }
    }
}
