//! Shared daemon runtime state, ordered document queue, and bounded NDJSON stdout helpers.

use std::sync::{Arc, RwLock};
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

/// Capacity of the ordered document sync/close/reextract command queue.
const DOC_QUEUE_CAPACITY: usize = 256;

/// Entry stored in `DaemonState::in_flight` pairing cancellation with unique identity.
#[derive(Debug, Clone)]
pub(crate) struct TrackedRequest {
    pub(crate) token: CancellationToken,
    pub(crate) identity: Arc<()>,
}

/// Ordered command executed on the dedicated document worker so `doc/sync`
/// tree-sitter parsing never stalls the stdin reader loop (`$/cancelRequest`, `system/shutdown`).
#[derive(Debug)]
pub(crate) enum DocCommand {
    Sync {
        params: DocSyncParams,
        max_file_size_bytes: usize,
        merge_mode: MergeLineComments,
    },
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

/// Central state shared across all concurrent RPC request tasks.
#[derive(Debug)]
pub(crate) struct DaemonState {
    pub(crate) started_at: Instant,
    pub(crate) config: RwLock<Arc<RuntimeConfig>>,
    pub(crate) config_lock: Mutex<()>,
    pub(crate) cache: TranslationCache,
    pub(crate) engine: TranslationEngine,
    pub(crate) docs: DocStore,
    pub(crate) doc_tx: mpsc::Sender<DocCommand>,
    pub(crate) in_flight: DashMap<RequestId, TrackedRequest>,
    pub(crate) tx_resp: mpsc::Sender<String>,
    pub(crate) log_controller: LogController,
    pub(crate) shutdown: Arc<Notify>,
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
        let (doc_tx, doc_rx) = mpsc::channel(DOC_QUEUE_CAPACITY);

        let state = Arc::new(Self {
            started_at: Instant::now(),
            config: RwLock::new(Arc::new(initial_config)),
            config_lock: Mutex::new(()),
            cache,
            engine,
            docs: DocStore::new(),
            doc_tx,
            in_flight: DashMap::new(),
            tx_resp,
            log_controller,
            shutdown: Arc::new(Notify::new()),
            shutdown_token: CancellationToken::new(),
        });

        spawn_status_forwarder(Arc::clone(&state));
        let doc_worker = spawn_doc_worker(Arc::clone(&state), doc_rx);
        Ok((state, doc_worker))
    }

    pub(crate) fn config_snapshot(&self) -> Arc<RuntimeConfig> {
        Arc::clone(&self.config.read().expect("config rwlock poisoned"))
    }

    pub(crate) fn set_config(&self, config: RuntimeConfig) {
        *self.config.write().expect("config rwlock poisoned") = Arc::new(config);
    }

    /// Wait until all previously queued `doc/sync` and `doc/close` commands have completed.
    pub(crate) async fn flush_doc_queue(&self) {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .doc_tx
            .send(DocCommand::Barrier { reply: reply_tx })
            .await
            .is_ok()
        {
            let _ = reply_rx.await;
        }
    }

    /// Trigger `reextract_all` serialized behind pending `doc/sync`/`doc/close` operations.
    pub(crate) async fn reextract_all_ordered(&self, merge_mode: MergeLineComments) {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .doc_tx
            .send(DocCommand::ReextractAll {
                merge_mode,
                reply: reply_tx,
            })
            .await
            .is_ok()
        {
            let _ = reply_rx.await;
        }
    }

    pub(crate) async fn send_response_async(&self, response: &RpcResponse) {
        if let Ok(line) = serde_json::to_string(response) {
            let _ = self.tx_resp.send(line).await;
        }
    }

    pub(crate) fn send_response_nonblocking(&self, response: &RpcResponse) {
        if let Ok(line) = serde_json::to_string(response) {
            let _ = self.tx_resp.try_send(line);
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
    mut rx: mpsc::Receiver<DocCommand>,
) -> tokio::task::JoinHandle<()> {
    let weak = Arc::downgrade(&state);
    drop(state);
    tokio::spawn(async move {
        while let Some(cmd) = rx.recv().await {
            let Some(state) = weak.upgrade() else {
                break;
            };
            match cmd {
                DocCommand::Sync {
                    params,
                    max_file_size_bytes,
                    merge_mode,
                } => {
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
                DocCommand::Close { uri } => {
                    state.docs.close(&uri);
                    tracing::debug!(uri = %uri, "processed doc/close");
                }
                DocCommand::ReextractAll { merge_mode, reply } => {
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
                DocCommand::Barrier { reply } => {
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
