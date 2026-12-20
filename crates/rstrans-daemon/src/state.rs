//! Shared daemon runtime state, ordered document queue, and bounded NDJSON stdout helpers.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex as StdMutex, RwLock};
use std::time::Instant;

use dashmap::DashMap;
use rstrans_cache::{CacheBackend, TranslationCache};
use rstrans_engine::TranslationEngine;
use rstrans_extract::{DocStore, MergeLineComments};
use rstrans_protocol::config::RuntimeConfig;
use rstrans_protocol::rpc::{RequestId, RpcNotification, RpcResponse, methods};
use rstrans_protocol::types::{DocSyncParams, StatusNotification};
use tokio::sync::{Mutex, Notify, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::logging::LogController;
use crate::store_adapter::CacheStoreAdapter;

/// Entry stored in `DaemonState::in_flight` pairing cancellation with unique identity.
#[derive(Debug, Clone)]
pub(crate) struct TrackedRequest {
    pub(crate) token: CancellationToken,
    pub(crate) identity: Arc<()>,
}

/// Coalesced per-URI document operation executed strictly inside one FIFO batch segment.
#[derive(Debug)]
enum PendingUriOp {
    Sync(DocSyncParams),
    Close,
}

#[derive(Debug, Default)]
struct UriBatch {
    order: VecDeque<String>,
    ops: HashMap<String, PendingUriOp>,
}

impl UriBatch {
    fn upsert(&mut self, uri: String, op: PendingUriOp) {
        if let Some(existing) = self.ops.get_mut(&uri) {
            *existing = op;
        } else {
            self.order.push_back(uri.clone());
            self.ops.insert(uri, op);
        }
    }

    fn pop_front(&mut self) -> Option<(String, PendingUriOp)> {
        while let Some(uri) = self.order.pop_front() {
            if let Some(op) = self.ops.remove(&uri) {
                return Some((uri, op));
            }
        }
        None
    }

    fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }
}

#[derive(Debug)]
enum DocSegment {
    Batch(UriBatch),
    ReextractAll {
        merge_mode: MergeLineComments,
        reply: oneshot::Sender<()>,
    },
    Barrier {
        reply: oneshot::Sender<()>,
    },
}

#[derive(Debug)]
enum PoppedDocWork {
    Sync(DocSyncParams),
    Close {
        uri: String,
    },
    ReextractAll {
        merge_mode: MergeLineComments,
        reply: oneshot::Sender<()>,
    },
    Barrier {
        reply: oneshot::Sender<()>,
    },
}

#[derive(Debug, Default)]
struct DocQueueInner {
    closed: bool,
    segments: VecDeque<DocSegment>,
}

/// Non-blocking, latest-wins coalescing command queue preserving FIFO causal ordering
/// across `doc/sync`, `doc/close`, `reextract_all`, and flush barriers.
#[derive(Debug, Default)]
pub(crate) struct DocQueue {
    inner: StdMutex<DocQueueInner>,
    notify: Notify,
}

impl DocQueue {
    pub(crate) fn enqueue_sync(&self, params: DocSyncParams) {
        let uri = params.uri.clone();
        self.upsert_uri_op(uri, PendingUriOp::Sync(params));
    }

    pub(crate) fn enqueue_close(&self, uri: String) {
        self.upsert_uri_op(uri, PendingUriOp::Close);
    }

    fn lock_inner(&self) -> std::sync::MutexGuard<'_, DocQueueInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn upsert_uri_op(&self, uri: String, op: PendingUriOp) {
        let mut inner = self.lock_inner();
        if inner.closed {
            return;
        }
        if let Some(DocSegment::Batch(batch)) = inner.segments.back_mut() {
            batch.upsert(uri, op);
        } else {
            let mut batch = UriBatch::default();
            batch.upsert(uri, op);
            inner.segments.push_back(DocSegment::Batch(batch));
        }
        drop(inner);
        self.notify.notify_one();
    }

    pub(crate) fn enqueue_reextract(&self, merge_mode: MergeLineComments) -> oneshot::Receiver<()> {
        let (reply_tx, reply_rx) = oneshot::channel();
        let mut inner = self.lock_inner();
        if inner.closed {
            return reply_rx;
        }
        inner.segments.push_back(DocSegment::ReextractAll {
            merge_mode,
            reply: reply_tx,
        });
        drop(inner);
        self.notify.notify_one();
        reply_rx
    }

    pub(crate) fn enqueue_barrier(&self) -> oneshot::Receiver<()> {
        let (reply_tx, reply_rx) = oneshot::channel();
        let mut inner = self.lock_inner();
        if inner.closed {
            return reply_rx;
        }
        inner
            .segments
            .push_back(DocSegment::Barrier { reply: reply_tx });
        drop(inner);
        self.notify.notify_one();
        reply_rx
    }

    pub(crate) fn close(&self) {
        let mut inner = self.lock_inner();
        inner.closed = true;
        drop(inner);
        self.notify.notify_waiters();
    }

    async fn next_work(&self) -> Option<PoppedDocWork> {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut inner = self.lock_inner();
                if let Some(work) = pop_next_segment_item(&mut inner.segments) {
                    return Some(work);
                }
                if inner.closed {
                    return None;
                }
            }
            notified.await;
        }
    }
}

fn pop_next_segment_item(segments: &mut VecDeque<DocSegment>) -> Option<PoppedDocWork> {
    while let Some(front) = segments.front_mut() {
        match front {
            DocSegment::Batch(batch) => {
                if let Some((uri, op)) = batch.pop_front() {
                    if batch.is_empty() {
                        segments.pop_front();
                    }
                    return Some(match op {
                        PendingUriOp::Sync(params) => PoppedDocWork::Sync(params),
                        PendingUriOp::Close => PoppedDocWork::Close { uri },
                    });
                }
                segments.pop_front();
            }
            DocSegment::ReextractAll { .. } => {
                if let Some(DocSegment::ReextractAll { merge_mode, reply }) = segments.pop_front() {
                    return Some(PoppedDocWork::ReextractAll { merge_mode, reply });
                }
            }
            DocSegment::Barrier { .. } => {
                if let Some(DocSegment::Barrier { reply }) = segments.pop_front() {
                    return Some(PoppedDocWork::Barrier { reply });
                }
            }
        }
    }
    None
}

/// Central state shared across all concurrent RPC request tasks.
#[derive(Debug)]
pub(crate) struct DaemonState {
    pub(crate) started_at: Instant,
    pub(crate) config: RwLock<Arc<RuntimeConfig>>,
    pub(crate) config_lock: Mutex<()>,
    pub(crate) cache: TranslationCache,
    pub(crate) engine: TranslationEngine,
    pub(crate) docs: DocStore,
    pub(crate) doc_queue: Arc<DocQueue>,
    pub(crate) in_flight: DashMap<RequestId, TrackedRequest>,
    pub(crate) tx_resp: mpsc::Sender<String>,
    pub(crate) log_controller: LogController,
    pub(crate) shutdown_token: CancellationToken,
}

impl DaemonState {
    pub(crate) fn new(
        backend: CacheBackend,
        initial_config: RuntimeConfig,
        tx_resp: mpsc::Sender<String>,
        log_controller: LogController,
    ) -> anyhow::Result<(Arc<Self>, tokio::task::JoinHandle<()>)> {
        let cache = TranslationCache::open(backend, initial_config.cache.clone())?;
        let store = Arc::new(CacheStoreAdapter::new(cache.clone()));
        let engine = TranslationEngine::new(initial_config.clone(), store)?;
        let doc_queue = Arc::new(DocQueue::default());

        let state = Arc::new(Self {
            started_at: Instant::now(),
            config: RwLock::new(Arc::new(initial_config)),
            config_lock: Mutex::new(()),
            cache,
            engine,
            docs: DocStore::new(),
            doc_queue: Arc::clone(&doc_queue),
            in_flight: DashMap::new(),
            tx_resp,
            log_controller,
            shutdown_token: CancellationToken::new(),
        });

        spawn_status_forwarder(Arc::clone(&state));
        let doc_worker = spawn_doc_worker(Arc::clone(&state), doc_queue);
        Ok((state, doc_worker))
    }

    pub(crate) fn config_snapshot(&self) -> Arc<RuntimeConfig> {
        Arc::clone(
            &self
                .config
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    pub(crate) fn set_config(&self, config: RuntimeConfig) {
        *self
            .config
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(config);
    }

    /// Wait until all previously queued `doc/sync` and `doc/close` commands have completed.
    pub(crate) async fn flush_doc_queue(&self) {
        let reply_rx = self.doc_queue.enqueue_barrier();
        let _ = reply_rx.await;
    }

    /// Trigger `reextract_all` serialized behind pending `doc/sync`/`doc/close` operations.
    pub(crate) async fn reextract_all_ordered(&self, merge_mode: MergeLineComments) {
        let reply_rx = self.doc_queue.enqueue_reextract(merge_mode);
        let _ = reply_rx.await;
    }

    pub(crate) async fn send_response_async(&self, response: &RpcResponse) {
        match serde_json::to_string(response) {
            Ok(line) => {
                let _ = self.tx_resp.send(line).await;
            }
            Err(err) => {
                tracing::error!(error = %err, "failed to serialize JSON-RPC response");
            }
        }
    }

    pub(crate) fn send_notification_nonblocking(&self, notification: &RpcNotification) {
        if let Ok(line) = serde_json::to_string(notification) {
            let _ = self.tx_resp.try_send(line);
        }
    }

    pub(crate) fn emit_status(&self, status: &StatusNotification) {
        if let Ok(notif) = RpcNotification::try_new(methods::STATUS, status) {
            self.send_notification_nonblocking(&notif);
        }
    }
}

fn spawn_doc_worker(
    state: Arc<DaemonState>,
    doc_queue: Arc<DocQueue>,
) -> tokio::task::JoinHandle<()> {
    let weak = Arc::downgrade(&state);
    drop(state);
    tokio::spawn(async move {
        while let Some(cmd) = doc_queue.next_work().await {
            let Some(state) = weak.upgrade() else {
                break;
            };
            match cmd {
                PoppedDocWork::Sync(params) => {
                    // Snapshot config inside the worker so concurrent config/update + reextract_all
                    // can never race against a stale merge_mode captured on the stdin reader loop.
                    let cfg = state.config_snapshot();
                    let max_file_size_bytes = cfg.extract.max_file_size_bytes;
                    let merge_mode = if cfg.extract.merge_adjacent_line_comments {
                        MergeLineComments::Enabled
                    } else {
                        MergeLineComments::Disabled
                    };
                    let state_for_blocking = Arc::clone(&state);
                    match tokio::task::spawn_blocking(move || {
                        state_for_blocking.docs.sync_with_options(
                            params,
                            max_file_size_bytes,
                            merge_mode,
                        )
                    })
                    .await
                    {
                        Ok(outcome) => tracing::debug!(?outcome, "processed doc/sync"),
                        Err(err) => tracing::error!(error = %err, "doc/sync task failed"),
                    }
                }
                PoppedDocWork::Close { uri } => {
                    state.docs.close(&uri);
                    tracing::debug!(uri = %uri, "processed doc/close");
                }
                PoppedDocWork::ReextractAll { merge_mode, reply } => {
                    let state_for_blocking = Arc::clone(&state);
                    if let Err(err) = tokio::task::spawn_blocking(move || {
                        state_for_blocking.docs.reextract_all(merge_mode);
                    })
                    .await
                    {
                        tracing::error!(error = %err, "reextract_all task failed");
                    }
                    let _ = reply.send(());
                }
                PoppedDocWork::Barrier { reply } => {
                    let _ = reply.send(());
                }
            }
        }
    })
}

fn spawn_status_forwarder(state: Arc<DaemonState>) {
    let mut rx = state.engine.subscribe_status();
    let weak = Arc::downgrade(&state);
    drop(state);
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(status) => {
                    let Some(state) = weak.upgrade() else {
                        break;
                    };
                    state.emit_status(&status);
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    let Some(state) = weak.upgrade() else {
                        break;
                    };
                    tracing::debug!(skipped, "status notification receiver lagged; resyncing");
                    state.emit_status(&state.engine.status_snapshot());
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sync_params(uri: &str, version: i32, text: &str) -> DocSyncParams {
        DocSyncParams {
            uri: uri.to_owned(),
            language_id: "rust".to_owned(),
            version,
            text: text.to_owned(),
        }
    }

    #[tokio::test]
    async fn doc_queue_coalesces_same_uri_and_preserves_fifo_across_uris() {
        let queue = DocQueue::default();
        queue.enqueue_sync(sync_params("file:///a.rs", 1, "v1"));
        queue.enqueue_sync(sync_params("file:///b.rs", 1, "b1"));
        queue.enqueue_sync(sync_params("file:///a.rs", 2, "v2"));
        queue.enqueue_close("file:///b.rs".to_owned());

        let first = queue.next_work().await.expect("first work item");
        match first {
            PoppedDocWork::Sync(p) => {
                assert_eq!(p.uri, "file:///a.rs", "first URI should keep FIFO slot");
                assert_eq!(p.version, 2, "same-URI sync should coalesce to latest");
            }
            other => panic!("expected Sync for a.rs, got {other:?}"),
        }

        let second = queue.next_work().await.expect("second work item");
        match second {
            PoppedDocWork::Close { uri } => {
                assert_eq!(
                    uri, "file:///b.rs",
                    "close should override pending sync for b.rs in the same batch"
                );
            }
            other => panic!("expected Close for b.rs, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn doc_queue_preserves_barrier_and_reextract_ordering_boundaries() {
        let queue = DocQueue::default();
        queue.enqueue_sync(sync_params("file:///a.rs", 1, "before"));
        let _barrier_rx = queue.enqueue_barrier();
        queue.enqueue_sync(sync_params("file:///a.rs", 2, "after-barrier"));
        let _reextract_rx = queue.enqueue_reextract(MergeLineComments::Disabled);
        queue.close();

        // Post-close enqueues must be ignored.
        queue.enqueue_sync(sync_params("file:///ignored.rs", 1, "ignored"));

        let w1 = queue.next_work().await.expect("sync before barrier");
        assert!(
            matches!(w1, PoppedDocWork::Sync(ref p) if p.version == 1),
            "sync before barrier must not coalesce with sync after barrier: {w1:?}"
        );
        let w2 = queue.next_work().await.expect("barrier");
        assert!(
            matches!(w2, PoppedDocWork::Barrier { .. }),
            "expected Barrier second, got {w2:?}"
        );
        let w3 = queue.next_work().await.expect("sync after barrier");
        assert!(
            matches!(w3, PoppedDocWork::Sync(ref p) if p.version == 2),
            "expected v2 sync third, got {w3:?}"
        );
        let w4 = queue.next_work().await.expect("reextract");
        assert!(
            matches!(
                w4,
                PoppedDocWork::ReextractAll {
                    merge_mode: MergeLineComments::Disabled,
                    ..
                }
            ),
            "expected ReextractAll fourth, got {w4:?}"
        );
        assert!(
            queue.next_work().await.is_none(),
            "closed drained queue must yield None"
        );
    }
}
