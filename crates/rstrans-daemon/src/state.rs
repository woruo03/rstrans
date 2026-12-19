//! Shared daemon runtime state and serialized NDJSON stdout helpers.

use std::sync::{Arc, RwLock};
use std::time::Instant;

use dashmap::DashMap;
use rstrans_cache::{CacheBackend, TranslationCache};
use rstrans_engine::TranslationEngine;
use rstrans_extract::DocStore;
use rstrans_protocol::config::RuntimeConfig;
use rstrans_protocol::rpc::{RequestId, RpcNotification, RpcResponse, methods};
use rstrans_protocol::types::StatusNotification;
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;

use crate::logging::LogController;
use crate::store_adapter::CacheStoreAdapter;

/// Central state shared across all concurrent RPC request tasks.
#[derive(Debug)]
pub(crate) struct DaemonState {
    pub(crate) started_at: Instant,
    pub(crate) config: RwLock<RuntimeConfig>,
    pub(crate) workspace_roots: RwLock<Vec<String>>,
    pub(crate) cache: TranslationCache,
    pub(crate) engine: TranslationEngine,
    pub(crate) docs: DocStore,
    pub(crate) in_flight: DashMap<RequestId, CancellationToken>,
    pub(crate) tx_out: mpsc::UnboundedSender<String>,
    pub(crate) log_controller: LogController,
    pub(crate) shutdown: Notify,
}

impl DaemonState {
    pub(crate) fn new(
        backend: CacheBackend,
        initial_config: RuntimeConfig,
        tx_out: mpsc::UnboundedSender<String>,
        log_controller: LogController,
    ) -> anyhow::Result<Arc<Self>> {
        let cache = TranslationCache::open(backend, initial_config.cache.clone())?;
        let store = Arc::new(CacheStoreAdapter::new(cache.clone()));
        let engine = TranslationEngine::new(initial_config.clone(), store)?;

        let state = Arc::new(Self {
            started_at: Instant::now(),
            config: RwLock::new(initial_config),
            workspace_roots: RwLock::new(Vec::new()),
            cache,
            engine,
            docs: DocStore::new(),
            in_flight: DashMap::new(),
            tx_out,
            log_controller,
            shutdown: Notify::new(),
        });

        spawn_status_forwarder(Arc::clone(&state));
        Ok(state)
    }

    pub(crate) fn config_snapshot(&self) -> RuntimeConfig {
        self.config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn set_config(&self, config: RuntimeConfig, workspace_roots: Vec<String>) {
        *self
            .config
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = config;
        *self
            .workspace_roots
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = workspace_roots;
    }

    pub(crate) fn send_response(&self, response: &RpcResponse) {
        if let Ok(line) = serde_json::to_string(response) {
            let _ = self.tx_out.send(line);
        }
    }

    pub(crate) fn send_notification(&self, notification: &RpcNotification) {
        if let Ok(line) = serde_json::to_string(notification) {
            let _ = self.tx_out.send(line);
        }
    }

    pub(crate) fn emit_status(&self, status: &StatusNotification) {
        if let Ok(notif) = RpcNotification::try_new(methods::STATUS, status) {
            self.send_notification(&notif);
        }
    }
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
