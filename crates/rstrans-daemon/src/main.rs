//! NDJSON JSON-RPC daemon binary for `rstrans`.

mod glossary_loader;
mod handler;
mod logging;
mod state;
mod store_adapter;

use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, ValueEnum};
use rstrans_cache::CacheBackend;
use rstrans_protocol::config::{LogLevel, RuntimeConfig};
use rstrans_protocol::error::{INVALID_REQUEST, PARSE_ERROR};
use rstrans_protocol::rpc::{IncomingMessage, RpcError, RpcResponse};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::handler::{InFlightGuard, handle_notification, handle_request};
use crate::logging::{LogSink, init_tracing};
use crate::state::DaemonState;

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliLogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl From<CliLogLevel> for LogLevel {
    fn from(value: CliLogLevel) -> Self {
        match value {
            CliLogLevel::Error => Self::Error,
            CliLogLevel::Warn => Self::Warn,
            CliLogLevel::Info => Self::Info,
            CliLogLevel::Debug => Self::Debug,
            CliLogLevel::Trace => Self::Trace,
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "rstrans-daemon",
    version,
    about = "RsTrans NDJSON JSON-RPC daemon"
)]
struct Args {
    /// Directory storing persistent SQLite cache (`cache.db`); uses in-memory cache if omitted.
    #[arg(long)]
    cache_dir: Option<PathBuf>,
    /// Minimum tracing verbosity emitted to stderr.
    #[arg(long, value_enum, default_value_t = CliLogLevel::Info)]
    log_level: CliLogLevel,
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(run_daemon(args));
    // `tokio::io::stdin()` uses a blocking worker thread that stays parked on `read(0)`
    // until the parent closes stdin; shutting down in the background lets the process
    // exit cleanly with code 0 after SQLite checkpoint and stdout flush have completed.
    runtime.shutdown_background();
    result
}

async fn run_daemon(args: Args) -> anyhow::Result<()> {
    let log_level: LogLevel = args.log_level.into();

    let log_sink = LogSink::new();
    let log_controller = init_tracing(log_level, Arc::clone(&log_sink));

    let backend = match args.cache_dir {
        Some(dir) => {
            std::fs::create_dir_all(&dir)?;
            CacheBackend::Persistent(dir.join("cache.db"))
        }
        None => CacheBackend::InMemory,
    };

    let (tx_out, rx_out) = mpsc::unbounded_channel::<String>();
    let writer_handle = tokio::spawn(stdout_writer_loop(rx_out));
    log_sink.attach(tx_out.clone());

    let mut initial_config = RuntimeConfig::default();
    initial_config.logging.level = log_level;
    let state = DaemonState::new(backend, initial_config, tx_out, log_controller)?;

    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        "rstrans-daemon started"
    );

    // Emit initial provider status snapshot on startup.
    state.emit_status(&state.engine.status_snapshot());

    let stdin = BufReader::new(tokio::io::stdin());
    let mut lines = stdin.lines();
    let mut shutdown_requested = false;

    loop {
        tokio::select! {
            biased;
            () = state.shutdown.notified() => {
                shutdown_requested = true;
                break;
            }
            line_res = lines.next_line() => {
                match line_res {
                    Ok(Some(raw)) => {
                        let line = raw.trim();
                        if line.is_empty() {
                            continue;
                        }
                        dispatch_line(&state, line);
                    }
                    Ok(None) => {
                        tracing::info!("stdin closed; shutting down daemon");
                        break;
                    }
                    Err(err) => {
                        tracing::error!(error = %err, "failed reading stdin line");
                        break;
                    }
                }
            }
        }
    }

    if shutdown_requested {
        tracing::info!("graceful shutdown requested via system/shutdown");
    }

    if let Err(err) = state.cache.shutdown().await {
        tracing::warn!(error = %err, "error while shutting down cache worker");
    }

    // Drop all senders so the stdout writer flushes queued frames (including shutdown response) and exits.
    log_sink.detach();
    drop(state);
    drop(log_sink);
    let _ = writer_handle.await;

    Ok(())
}

fn dispatch_line(state: &Arc<DaemonState>, line: &str) {
    match IncomingMessage::parse_line(line) {
        Ok(IncomingMessage::Notification(notif)) => {
            handle_notification(state, notif);
        }
        Ok(IncomingMessage::Request(req)) => {
            let state_clone = Arc::clone(state);
            let req_id = req.id.clone();
            tokio::spawn(async move {
                let (guard, cancel) = InFlightGuard::register(Arc::clone(&state_clone), req_id);
                let (response, is_shutdown) =
                    handle_request(Arc::clone(&state_clone), req, cancel).await;
                drop(guard);
                state_clone.send_response(&response);
                if is_shutdown {
                    state_clone.shutdown.notify_waiters();
                }
            });
        }
        Err(err) => {
            let code = match err {
                rstrans_protocol::error::ProtocolError::InvalidJson(_) => PARSE_ERROR,
                _ => INVALID_REQUEST,
            };
            let resp = RpcResponse::err(None, RpcError::new(code, err.to_string()));
            state.send_response(&resp);
        }
    }
}

async fn stdout_writer_loop(mut rx: mpsc::UnboundedReceiver<String>) {
    let mut stdout = tokio::io::stdout();
    while let Some(mut line) = rx.recv().await {
        line.push('\n');
        if stdout.write_all(line.as_bytes()).await.is_err() {
            break;
        }
        if stdout.flush().await.is_err() {
            break;
        }
    }
    let _ = stdout.flush().await;
}
