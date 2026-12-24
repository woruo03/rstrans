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
use rstrans_protocol::error::{INTERNAL_ERROR, INVALID_REQUEST, PARSE_ERROR, ProtocolError};
use rstrans_protocol::rpc::{IncomingMessage, RequestId, RpcError, RpcResponse};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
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

#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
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
            tokio::fs::create_dir_all(&dir).await?;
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
        state.shutdown_token.clone(),
    ));

    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        "rstrans-daemon started"
    );

    // Emit initial provider status snapshot on startup.
    state.emit_status(&state.engine.status_snapshot());

    let mut line_reader = BoundedLineReader::new(BufReader::new(tokio::io::stdin()));
    let mut tasks: JoinSet<()> = JoinSet::new();
    let mut shutdown_requested = false;
    #[cfg(unix)]
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;

    loop {
        tokio::select! {
            biased;
            () = state.shutdown_token.cancelled() => {
                shutdown_requested = true;
                break;
            }
            ctrl_c_res = tokio::signal::ctrl_c() => {
                if let Err(err) = ctrl_c_res {
                    tracing::warn!(error = %err, "failed to listen for SIGINT");
                }
                shutdown_requested = true;
                break;
            }
            Some(()) = async {
                #[cfg(unix)]
                { sigterm.recv().await }
                #[cfg(not(unix))]
                { std::future::pending::<Option<()>>().await }
            } => {
                shutdown_requested = true;
                break;
            }
            Some(joined) = tasks.join_next(), if !tasks.is_empty() => {
                if let Err(err) = joined {
                    tracing::error!(error = %err, "request task panicked or was cancelled unexpectedly");
                }
            }
            line_res = line_reader.next_line(MAX_LINE_BYTES) => {
                if !handle_line_outcome(&state, &mut tasks, line_res) {
                    break;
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

fn handle_line_outcome(
    state: &Arc<DaemonState>,
    tasks: &mut JoinSet<()>,
    line_res: std::io::Result<ReadLineOutcome>,
) -> bool {
    match line_res {
        Ok(ReadLineOutcome::Line(raw_bytes)) => {
            let Ok(raw_text) = String::from_utf8(raw_bytes) else {
                let resp = RpcResponse::err(
                    None,
                    RpcError::new(PARSE_ERROR, "invalid UTF-8 sequence in NDJSON line"),
                );
                spawn_response_delivery(state, tasks, resp);
                return true;
            };
            let line = raw_text.trim();
            if !line.is_empty() {
                dispatch_line(state, tasks, line);
            }
            true
        }
        Ok(ReadLineOutcome::TooLong) => {
            let resp = RpcResponse::err(
                None,
                RpcError::new(
                    INVALID_REQUEST,
                    format!("NDJSON line exceeds maximum size ({MAX_LINE_BYTES} bytes)"),
                ),
            );
            spawn_response_delivery(state, tasks, resp);
            true
        }
        Ok(ReadLineOutcome::Eof) => {
            tracing::info!("stdin closed; shutting down daemon");
            false
        }
        Err(err) => {
            tracing::error!(error = %err, "failed reading stdin line");
            false
        }
    }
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

    // Close the doc queue and drop all senders so workers flush and exit cleanly.
    state.doc_queue.close();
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

/// Cancel-safe bounded NDJSON line reader that preserves partial-line state across
/// `tokio::select!` cancellations.
struct BoundedLineReader<R> {
    reader: R,
    buf: Vec<u8>,
    overflowed: bool,
}

impl<R: AsyncBufRead + Unpin> BoundedLineReader<R> {
    fn new(reader: R) -> Self {
        Self {
            reader,
            buf: Vec::new(),
            overflowed: false,
        }
    }

    async fn next_line(&mut self, max_bytes: usize) -> std::io::Result<ReadLineOutcome> {
        loop {
            let available = self.reader.fill_buf().await?;
            if available.is_empty() {
                if self.overflowed {
                    self.overflowed = false;
                    self.buf.clear();
                    return Ok(ReadLineOutcome::TooLong);
                }
                if self.buf.is_empty() {
                    return Ok(ReadLineOutcome::Eof);
                }
                let mut line = std::mem::take(&mut self.buf);
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(ReadLineOutcome::Line(line));
            }

            if let Some(pos) = available.iter().position(|&b| b == b'\n') {
                if !self.overflowed {
                    if pos <= max_bytes.saturating_sub(self.buf.len()) {
                        self.buf.extend_from_slice(&available[..pos]);
                    } else {
                        self.overflowed = true;
                        self.buf.clear();
                    }
                }
                self.reader.consume(pos + 1);
                if self.overflowed {
                    self.overflowed = false;
                    self.buf.clear();
                    return Ok(ReadLineOutcome::TooLong);
                }
                let mut line = std::mem::take(&mut self.buf);
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(ReadLineOutcome::Line(line));
            }

            let len = available.len();
            if !self.overflowed {
                if len <= max_bytes.saturating_sub(self.buf.len()) {
                    self.buf.extend_from_slice(available);
                } else {
                    self.overflowed = true;
                    self.buf.clear();
                }
            }
            self.reader.consume(len);
        }
    }
}

fn spawn_response_delivery(
    state: &Arc<DaemonState>,
    tasks: &mut JoinSet<()>,
    response: RpcResponse,
) {
    let state_clone = Arc::clone(state);
    tasks.spawn(async move {
        state_clone.send_response_async(&response).await;
    });
}

struct PanicResponseGuard {
    state: Arc<DaemonState>,
    id: Option<RequestId>,
}

impl PanicResponseGuard {
    fn new(state: Arc<DaemonState>, id: RequestId) -> Self {
        Self {
            state,
            id: Some(id),
        }
    }

    fn disarm(&mut self) {
        self.id = None;
    }
}

impl Drop for PanicResponseGuard {
    fn drop(&mut self) {
        if let Some(id) = self.id.take()
            && std::thread::panicking()
        {
            let resp =
                RpcResponse::error_for(id, RpcError::new(INTERNAL_ERROR, "internal daemon panic"));
            if let Ok(line) = serde_json::to_string(&resp) {
                let _ = self.state.tx_resp.try_send(line);
            }
        }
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
                spawn_response_delivery(state, tasks, resp);
                return;
            };
            let state_clone = Arc::clone(state);
            let req_id = req.id.clone();
            tasks.spawn(async move {
                let mut panic_guard = PanicResponseGuard::new(Arc::clone(&state_clone), req_id);
                let (response, is_shutdown) =
                    handle_request(Arc::clone(&state_clone), req, cancel).await;
                panic_guard.disarm();
                state_clone.send_response_async(&response).await;
                drop(guard);
                if is_shutdown {
                    state_clone.shutdown_token.cancel();
                }
            });
        }
        Err(err) => {
            let code = match err {
                ProtocolError::InvalidJson(_) => PARSE_ERROR,
                _ => INVALID_REQUEST,
            };
            let resp = RpcResponse::err(None, RpcError::new(code, err.to_string()));
            spawn_response_delivery(state, tasks, resp);
        }
    }
}

async fn stdout_writer_loop(
    mut rx_resp: mpsc::Receiver<String>,
    mut rx_log: mpsc::Receiver<String>,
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
            break;
        }
    }
    let _ = stdout.flush().await;
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncWriteExt, BufReader, duplex};
    use tokio::sync::oneshot;

    use super::{BoundedLineReader, ReadLineOutcome};

    #[tokio::test]
    async fn bounded_line_reader_preserves_partial_line_across_select_cancellation() {
        let (mut writer_half, server) = duplex(64);
        let mut reader = BoundedLineReader::new(BufReader::new(server));

        let (wake_tx, wake_rx) = oneshot::channel::<()>();
        drop(wake_tx);
        writer_half
            .write_all(br#"{"jsonrpc":"2.0","id":1,"#)
            .await
            .expect("write partial frame");
        writer_half.flush().await.expect("flush partial frame");

        // Trigger the competing select branch while the partial frame is already buffered.
        let mut wake_rx = wake_rx;
        let cancelled = tokio::select! {
            biased;
            () = async {
                let _ = (&mut wake_rx).await;
            } => true,
            _ = reader.next_line(1024) => false,
        };
        assert!(cancelled, "competing branch should fire");

        // Wait until next_line consumes the first chunk before cancelling it via select.
        let (tick_tx, tick_rx) = oneshot::channel::<()>();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            let _ = tick_tx.send(());
        });
        let interrupted = tokio::select! {
            _ = tick_rx => true,
            res = reader.next_line(1024) => {
                panic!("partial line must not complete yet: {res:?}");
            }
        };
        assert!(interrupted, "select should interrupt pending next_line");

        writer_half
            .write_all(br#""method":"system/ping"}"#)
            .await
            .expect("write remainder");
        writer_half.write_all(b"\n").await.expect("write newline");
        writer_half.flush().await.expect("flush remainder");

        let outcome = reader.next_line(1024).await.expect("read complete line");
        assert_eq!(
            outcome,
            ReadLineOutcome::Line(br#"{"jsonrpc":"2.0","id":1,"method":"system/ping"}"#.to_vec())
        );
    }

    #[tokio::test]
    async fn bounded_line_reader_recovers_after_too_long_line() {
        let input = b"0123456789abcdef\nshort\r\n";
        let mut reader = BoundedLineReader::new(BufReader::new(&input[..]));

        assert_eq!(
            reader.next_line(8).await.expect("read oversized line"),
            ReadLineOutcome::TooLong
        );
        assert_eq!(
            reader.next_line(8).await.expect("read following line"),
            ReadLineOutcome::Line(b"short".to_vec())
        );
        assert_eq!(
            reader.next_line(8).await.expect("read eof"),
            ReadLineOutcome::Eof
        );
    }

    #[tokio::test]
    async fn panic_response_guard_sends_internal_error_only_on_unwind() {
        use std::sync::Arc;
        use tokio::sync::mpsc;

        let (tx_resp, mut rx_resp) = mpsc::channel(4);
        let (tx_log, _rx_log) = mpsc::channel(4);
        let sink = crate::logging::LogSink::new();
        sink.attach(tx_log);
        let log_ctrl =
            crate::logging::init_tracing(rstrans_protocol::config::LogLevel::Error, sink);
        let (state, doc_worker) = crate::state::DaemonState::new(
            rstrans_cache::CacheBackend::InMemory,
            rstrans_protocol::config::RuntimeConfig::default(),
            tx_resp,
            log_ctrl,
        )
        .expect("init daemon state");

        // Normal drop without disarm must stay silent.
        {
            let _guard = super::PanicResponseGuard::new(
                Arc::clone(&state),
                rstrans_protocol::rpc::RequestId::Number(1),
            );
        }
        assert!(
            rx_resp.try_recv().is_err(),
            "non-panicking drop stays silent"
        );

        // Unwinding drop must emit JSON-RPC -32603 INTERNAL_ERROR.
        let panic_state = Arc::clone(&state);
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = super::PanicResponseGuard::new(
                panic_state,
                rstrans_protocol::rpc::RequestId::Number(2),
            );
            panic!("boom");
        }));
        assert!(res.is_err(), "closure panicked");
        let line = rx_resp.try_recv().expect("panic guard emits response");
        assert!(line.contains("-32603"), "expected INTERNAL_ERROR: {line}");
        assert!(line.contains("\"id\":2"), "expected matching id: {line}");

        state.doc_queue.close();
        let _ = state.cache.shutdown().await;
        drop(state);
        let _ = doc_worker.await;
    }
}
