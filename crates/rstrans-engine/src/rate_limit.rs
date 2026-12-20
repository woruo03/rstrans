//! Per-provider bulkhead semaphore and cancellable FIFO GCRA rate limiter.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rstrans_protocol::config::RateLimitConfig;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::circuit::{Clock, SystemClock};
use crate::error::EngineError;

const MIN_REFILL_PER_SEC: f64 = 0.05;

#[derive(Debug)]
struct GcraState {
    tat: Instant,
    emission_interval: Duration,
    burst_tolerance: Duration,
    max_concurrency: usize,
}

impl GcraState {
    fn new(config: &RateLimitConfig, now: Instant) -> Self {
        let (emission_interval, burst_tolerance) = derive_gcra_params(config);
        Self {
            tat: now,
            emission_interval,
            burst_tolerance,
            max_concurrency: config.max_concurrency.max(1),
        }
    }

    fn update(&mut self, config: &RateLimitConfig) {
        let (emission_interval, burst_tolerance) = derive_gcra_params(config);
        self.emission_interval = emission_interval;
        self.burst_tolerance = burst_tolerance;
    }

    fn reserve(&mut self, now: Instant) -> Duration {
        let base = if self.tat > now { self.tat } else { now };
        let new_tat = base.checked_add(self.emission_interval).unwrap_or(base);
        self.tat = new_tat;
        let allow_at = new_tat.checked_sub(self.burst_tolerance).unwrap_or(now);
        allow_at.saturating_duration_since(now)
    }

    fn refund(&mut self, interval: Duration, now: Instant) {
        let reduced = self.tat.checked_sub(interval).unwrap_or(now);
        self.tat = if reduced > now { reduced } else { now };
    }
}

fn derive_gcra_params(config: &RateLimitConfig) -> (Duration, Duration) {
    let burst = config.burst.max(1);
    let raw_rps = if config.requests_per_sec.is_finite() {
        config.requests_per_sec
    } else {
        MIN_REFILL_PER_SEC
    };
    let refill = raw_rps.max(MIN_REFILL_PER_SEC);
    let emission_secs = (1.0 / refill).clamp(1e-6, 3_600.0);
    let emission_interval = Duration::from_secs_f64(emission_secs);
    let burst_tolerance = emission_interval
        .checked_mul(burst)
        .unwrap_or(Duration::from_secs(3_600));
    (emission_interval, burst_tolerance)
}

struct ReservationGuard<'a> {
    bucket: &'a Mutex<GcraState>,
    clock: &'a dyn Clock,
    interval: Duration,
    active: bool,
}

impl Drop for ReservationGuard<'_> {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let now = self.clock.now();
        let mut state = lock_bucket(self.bucket);
        state.refund(self.interval, now);
    }
}

/// RAII permit holding one bulkhead concurrency slot until dropped.
#[derive(Debug)]
pub struct RateLimitPermit {
    _concurrency_permit: OwnedSemaphorePermit,
}

/// Combined bulkhead semaphore and FIFO GCRA rate limiter enforcing per-provider pacing.
#[derive(Debug, Clone)]
pub struct RateLimiter {
    semaphore: Arc<Semaphore>,
    bucket: Arc<Mutex<GcraState>>,
    clock: Arc<dyn Clock>,
}

impl RateLimiter {
    /// Construct a new [`RateLimiter`] from `config` using [`SystemClock`].
    pub fn new(config: &RateLimitConfig) -> Self {
        Self::with_clock(config, Arc::new(SystemClock))
    }

    /// Construct a new [`RateLimiter`] using an injectable [`Clock`] for deterministic tests.
    pub fn with_clock(config: &RateLimitConfig, clock: Arc<dyn Clock>) -> Self {
        let now = clock.now();
        let max_concurrency = config.max_concurrency.max(1);
        Self {
            semaphore: Arc::new(Semaphore::new(max_concurrency)),
            bucket: Arc::new(Mutex::new(GcraState::new(config, now))),
            clock,
        }
    }

    /// Return whether `config` has the same bulkhead concurrency cap as this limiter.
    pub fn matches_concurrency(&self, config: &RateLimitConfig) -> bool {
        let state = lock_bucket(&self.bucket);
        state.max_concurrency == config.max_concurrency.max(1)
    }

    /// Update rate/burst pacing parameters in place without resetting reserved slots or concurrency.
    pub fn update_pacing(&self, config: &RateLimitConfig) {
        let mut state = lock_bucket(&self.bucket);
        state.update(config);
    }

    /// Return the duration the next caller would wait without mutating state (for diagnostics/tests).
    #[cfg(feature = "test-util")]
    pub fn next_wait_estimate(&self) -> Duration {
        let now = self.clock.now();
        let state = lock_bucket(&self.bucket);
        let base = if state.tat > now { state.tat } else { now };
        let new_tat = base.checked_add(state.emission_interval).unwrap_or(base);
        let allow_at = new_tat.checked_sub(state.burst_tolerance).unwrap_or(now);
        allow_at.saturating_duration_since(now)
    }

    /// Acquire both a concurrency slot and a FIFO GCRA pacing slot, aborting immediately if
    /// `cancel` is triggered (and refunding the reserved slot on cancellation).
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

        let (wait, interval) = {
            let now = self.clock.now();
            let mut state = lock_bucket(&self.bucket);
            let wait = state.reserve(now);
            (wait, state.emission_interval)
        };

        if !wait.is_zero() {
            let mut guard = ReservationGuard {
                bucket: &self.bucket,
                clock: self.clock.as_ref(),
                interval,
                active: true,
            };
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(EngineError::Cancelled),
                () = tokio::time::sleep(wait) => {
                    guard.active = false;
                }
            }
        }

        Ok(RateLimitPermit {
            _concurrency_permit: concurrency_permit,
        })
    }
}

fn lock_bucket(mutex: &Mutex<GcraState>) -> std::sync::MutexGuard<'_, GcraState> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
