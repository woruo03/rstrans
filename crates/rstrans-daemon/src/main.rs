//! NDJSON JSON-RPC daemon binary for `rstrans`.

mod glossary_loader;
mod handler;
mod logging;
mod state;
mod store_adapter;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, ValueEnum};
use rstrans_cache::CacheBackend;
use rstrans_protocol::config::{LogLevel, RuntimeConfig};
use rstrans_protocol::error::{INVALID_REQUEST, PARSE_ERROR, ProtocolError};
use rstrans_protocol::rpc::{IncomingMessage, RpcError, RpcResponse};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::handler::{InFlightGuard, handle_notification, handle_request};
use crate::logging::{LogSink, init_tracing};
use crate::state::DaemonState;

/// Maximum accepted NDJSON line length on stdin (16 MiB).
const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
/// Bounded queue capacity for responses and status notifications.
const RESP_CHANNEL_CAPACITY: usize = 1024;
/// Bounded queue capacity for best-effort `rstrans/log` notifications.
const LOG_CHANNEL_CAPACITY: usize = 512;
/// Maximum time spent draining in-flight request tasks during graceful shutdown.
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(3);

enum ReadLineOutcome {
    Line(Vec<u8>),
    TooLong,
    Eof,
}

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

    let (tx_resp, rx_resp) = mpsc::channel::<String>(RESP_CHANNEL_CAPACITY);
    let (tx_log, rx_log) = mpsc::channel::<String>(LOG_CHANNEL_CAPACITY);
    log_sink.attach(tx_log);

    let mut initial_config = RuntimeConfig::default();
    initial_config.logging.level = log_level;
    let (state, doc_worker) = DaemonState::new(backend, initial_config, tx_resp, log_controller)?;

    let writer_handle = tokio::spawn(stdout_writer_loop(
        rx_resp,
        rx_log,
        Arc::clone(&state.shutdown),
        state.shutdown_token.clone(),
    ));

    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        "rstrans-daemon started"
    );

    // Emit initial provider status snapshot on startup.
    state.emit_status(&state.engine.status_snapshot());

    let mut stdin = BufReader::new(tokio::io::stdin());
    let mut tasks: JoinSet<()> = JoinSet::new();
    let mut shutdown_requested = false;

    loop {
        tokio::select! {
            biased;
            () = state.shutdown.notified() => {
                shutdown_requested = true;
                break;
            }
            Some(joined) = tasks.join_next(), if !tasks.is_empty() => {
                if let Err(err) = joined {
                    tracing::error!(error = %err, "request task panicked or was cancelled unexpectedly");
                }
            }
            line_res = read_bounded_line(&mut stdin, MAX_LINE_BYTES) => {
                match line_res {
                    Ok(ReadLineOutcome::Line(raw_bytes)) => {
                        let Ok(raw_text) = String::from_utf8(raw_bytes) else {
                            let resp = RpcResponse::err(
                                None,
                                RpcError::new(PARSE_ERROR, "invalid UTF-8 sequence in NDJSON line"),
                            );
                            state.send_response_nonblocking(&resp);
                            continue;
                        };
                        let line = raw_text.trim();
                        if line.is_empty() {
                            continue;
                        }
                        dispatch_line(&state, &mut tasks, line);
                    }
                    Ok(ReadLineOutcome::TooLong) => {
                        let resp = RpcResponse::err(
                            None,
                            RpcError::new(
                                INVALID_REQUEST,
                                format!("NDJSON line exceeds maximum size ({MAX_LINE_BYTES} bytes)"),
                            ),
                        );
                        state.send_response_nonblocking(&resp);
                    }
                    Ok(ReadLineOutcome::Eof) => {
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
        tracing::info!("graceful shutdown requested");
    }

    shutdown_daemon(state, log_sink, tasks, doc_worker, writer_handle).await;
    Ok(())
}

async fn shutdown_daemon(
    state: Arc<DaemonState>,
    log_sink: Arc<LogSink>,
    mut tasks: JoinSet<()>,
    doc_worker: tokio::task::JoinHandle<()>,
    writer_handle: tokio::task::JoinHandle<()>,
) {
    // Cancel all active request tasks and wait briefly for clean teardown before closing cache.
    state.shutdown_token.cancel();
    if tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, async {
        while let Some(joined) = tasks.join_next().await {
            if let Err(err) = joined {
                tracing::error!(error = %err, "request task failed during shutdown");
            }
        }
    })
    .await
    .is_err()
    {
        tracing::warn!("timed out draining in-flight tasks; aborting remaining tasks");
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
    }

    if let Err(err) = state.cache.shutdown().await {
        tracing::warn!(error = %err, "error while shutting down cache worker");
    }

    // Drop all senders so the doc worker and stdout writer flush queued frames and exit.
    log_sink.detach();
    drop(log_sink);
    drop(state);
    if let Err(err) = doc_worker.await {
        tracing::error!(error = %err, "document worker task failed");
    }
    if let Err(err) = writer_handle.await {
        tracing::error!(error = %err, "stdout writer task failed");
    }
}

async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<ReadLineOutcome> {
    let mut buf = Vec::new();
    let mut overflowed = false;

    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if overflowed {
                return Ok(ReadLineOutcome::TooLong);
            }
            if buf.is_empty() {
                return Ok(ReadLineOutcome::Eof);
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(ReadLineOutcome::Line(buf));
        }

        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if !overflowed {
                if pos <= max_bytes.saturating_sub(buf.len()) {
                    buf.extend_from_slice(&available[..pos]);
                } else {
                    overflowed = true;
                    buf.clear();
                }
            }
            reader.consume(pos + 1);
            if overflowed {
                return Ok(ReadLineOutcome::TooLong);
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(ReadLineOutcome::Line(buf));
        }

        let len = available.len();
        if !overflowed {
            if len <= max_bytes.saturating_sub(buf.len()) {
                buf.extend_from_slice(available);
            } else {
                overflowed = true;
                buf.clear();
            }
        }
        reader.consume(len);
    }
}

fn dispatch_line(state: &Arc<DaemonState>, tasks: &mut JoinSet<()>, line: &str) {
    match IncomingMessage::parse_line(line) {
        Ok(IncomingMessage::Notification(notif)) => {
            handle_notification(state, notif);
        }
        Ok(IncomingMessage::Request(req)) => {
            let Some((guard, cancel)) =
                InFlightGuard::register(Arc::clone(state), req.id.clone(), &state.shutdown_token)
            else {
                let resp = RpcResponse::error_for(
                    req.id,
                    RpcError::new(INVALID_REQUEST, "duplicate in-flight request id"),
                );
                state.send_response_nonblocking(&resp);
                return;
            };
            let state_clone = Arc::clone(state);
            tasks.spawn(async move {
                let (response, is_shutdown) =
                    handle_request(Arc::clone(&state_clone), req, cancel).await;
                drop(guard);
                state_clone.send_response_async(&response).await;
                if is_shutdown {
                    state_clone.shutdown.notify_waiters();
                }
            });
        }
        Err(err) => {
            let code = match err {
                ProtocolError::InvalidJson(_) => PARSE_ERROR,
                _ => INVALID_REQUEST,
            };
            let resp = RpcResponse::err(None, RpcError::new(code, err.to_string()));
            state.send_response_nonblocking(&resp);
        }
    }
}

async fn stdout_writer_loop(
    mut rx_resp: mpsc::Receiver<String>,
    mut rx_log: mpsc::Receiver<String>,
    shutdown: Arc<Notify>,
    shutdown_token: CancellationToken,
) {
    let mut stdout = tokio::io::stdout();
    let mut resp_open = true;
    let mut log_open = true;

    while resp_open || log_open {
        let mut line = tokio::select! {
            biased;
            maybe_resp = rx_resp.recv(), if resp_open => {
                if let Some(line) = maybe_resp {
                    line
                } else {
                    resp_open = false;
                    continue;
                }
            }
            maybe_log = rx_log.recv(), if log_open => {
                if let Some(line) = maybe_log {
                    line
                } else {
                    log_open = false;
                    continue;
                }
            }
        };
        line.push('\n');
        if stdout.write_all(line.as_bytes()).await.is_err() || stdout.flush().await.is_err() {
            shutdown_token.cancel();
            shutdown.notify_waiters();
            break;
        }
    }
    let _ = stdout.flush().await;
}
