//! Single-flight in-flight deduplication table for concurrent translation requests.
//!
//! When multiple callers request the same key simultaneously, only one upstream task runs.
//! If *every* waiter cancels before completion, the upstream task's cancellation token is
//! triggered. If the upstream response arrives despite waiter cancellation, the optional
//! `on_complete` hook still persists the result to cache.

use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use dashmap::DashMap;
use dashmap::mapref::entry::Entry;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::error::EngineError;

struct Flight<V> {
    tx: watch::Sender<Option<Result<V, EngineError>>>,
    waiters: AtomicUsize,
    upstream_cancel: CancellationToken,
}

impl<V> fmt::Debug for Flight<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Flight")
            .field("waiters", &self.waiters.load(Ordering::Relaxed))
            .field("cancelled", &self.upstream_cancel.is_cancelled())
            .finish_non_exhaustive()
    }
}

struct TaskCleanupGuard<V> {
    key: String,
    map: Arc<DashMap<String, Arc<Flight<V>>>>,
    flight: Arc<Flight<V>>,
    completed: bool,
}

impl<V> Drop for TaskCleanupGuard<V> {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        // Task panicked or was aborted before delivering a result: notify waiters and evict
        // so the key is never poisoned.
        let _ = self.flight.tx.send_if_modified(|slot| {
            if slot.is_none() {
                *slot = Some(Err(EngineError::InvalidResponse(
                    "single-flight task aborted".to_owned(),
                )));
                true
            } else {
                false
            }
        });
        self.map
            .remove_if(&self.key, |_, current| Arc::ptr_eq(current, &self.flight));
    }
}

struct WaiterGuard<V> {
    key: String,
    map: Arc<DashMap<String, Arc<Flight<V>>>>,
    flight: Arc<Flight<V>>,
    completed: bool,
}

impl<V> Drop for WaiterGuard<V> {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        if self.flight.waiters.fetch_sub(1, Ordering::AcqRel) == 1 {
            // Atomically verify no new waiter joined before cancelling upstream and evicting.
            let removed = self.map.remove_if(&self.key, |_, current| {
                Arc::ptr_eq(current, &self.flight)
                    && self.flight.waiters.load(Ordering::Acquire) == 0
                    && self.flight.tx.borrow().is_none()
            });
            if removed.is_some() {
                self.flight.upstream_cancel.cancel();
            }
        }
    }
}

/// Deduplicates concurrent async operations keyed by `String`.
#[derive(Debug)]
pub struct SingleFlight<V> {
    flights: Arc<DashMap<String, Arc<Flight<V>>>>,
}

impl<V> Clone for SingleFlight<V> {
    fn clone(&self) -> Self {
        Self {
            flights: Arc::clone(&self.flights),
        }
    }
}

impl<V> Default for SingleFlight<V> {
    fn default() -> Self {
        Self {
            flights: Arc::new(DashMap::new()),
        }
    }
}

impl<V: Clone + Send + Sync + 'static> SingleFlight<V> {
    /// Create an empty single-flight table.
    pub fn new() -> Self {
        Self::default()
    }

    /// Execute `work` once for `key` across concurrent callers.
    ///
    /// Followers attach to the active flight. If all waiters cancel via `cancel`,
    /// the token passed to `work` is cancelled.
    pub async fn execute<F, Fut>(
        &self,
        key: String,
        cancel: &CancellationToken,
        work: F,
    ) -> Result<V, EngineError>
    where
        F: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = Result<V, EngineError>> + Send + 'static,
    {
        if cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }

        let (flight, is_leader) = match self.flights.entry(key.clone()) {
            Entry::Occupied(existing) => {
                let entry = Arc::clone(existing.get());
                entry.waiters.fetch_add(1, Ordering::AcqRel);
                (entry, false)
            }
            Entry::Vacant(slot) => {
                let (tx, _rx) = watch::channel(None);
                let entry = Arc::new(Flight {
                    tx,
                    waiters: AtomicUsize::new(1),
                    upstream_cancel: CancellationToken::new(),
                });
                slot.insert(Arc::clone(&entry));
                (entry, true)
            }
        };

        let mut rx = flight.tx.subscribe();
        if is_leader {
            let task_map = Arc::clone(&self.flights);
            let task_key = key.clone();
            let task_flight = Arc::clone(&flight);
            let upstream_cancel = flight.upstream_cancel.clone();
            tokio::spawn(async move {
                let mut cleanup = TaskCleanupGuard {
                    key: task_key,
                    map: task_map,
                    flight: task_flight,
                    completed: false,
                };
                let result = work(upstream_cancel).await;
                cleanup.completed = true;
                let _ = cleanup.flight.tx.send(Some(result));
                cleanup.map.remove_if(&cleanup.key, |_, current| {
                    Arc::ptr_eq(current, &cleanup.flight)
                });
            });
        }

        let mut guard = WaiterGuard {
            key,
            map: Arc::clone(&self.flights),
            flight: Arc::clone(&flight),
            completed: false,
        };

        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(EngineError::Cancelled),
            res = rx.wait_for(Option::is_some) => {
                guard.completed = true;
                match res {
                    Ok(value_ref) => value_ref
                        .as_ref()
                        .cloned()
                        .unwrap_or(Err(EngineError::Cancelled)),
                    Err(_) => Err(EngineError::Cancelled),
                }
            }
        }
    }
}
