//! Stderr-only tracing initialization and bounded `rstrans/log` notification forwarding.

use std::fmt;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use rstrans_protocol::config::LogLevel;
use rstrans_protocol::rpc::{RpcNotification, methods};
use rstrans_protocol::types::LogNotification;
use tokio::sync::mpsc;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Registry, reload};

/// Shared handle allowing the tracing layer to forward log events over a bounded
/// NDJSON stdout channel once the writer task has started.
///
/// Under backpressure, excess `rstrans/log` notifications are dropped via
/// `try_send` so responses are never stalled and memory remains bounded.
#[derive(Debug, Default)]
pub(crate) struct LogSink {
    tx: Mutex<Option<mpsc::Sender<String>>>,
}

impl LogSink {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub(crate) fn attach(&self, tx: mpsc::Sender<String>) {
        let mut guard = self
            .tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(tx);
    }

    pub(crate) fn detach(&self) {
        let mut guard = self
            .tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = None;
    }

    fn emit(&self, notification: &LogNotification) {
        let Ok(guard) = self.tx.lock() else {
            return;
        };
        let sender = guard.as_ref().cloned();
        drop(guard);
        let Some(tx) = sender else {
            return;
        };
        if let Ok(envelope) = RpcNotification::try_new(methods::LOG, notification)
            && let Ok(line) = serde_json::to_string(&envelope)
        {
            let _ = tx.try_send(line);
        }
    }
}

struct MessageVisitor {
    message: String,
    fields: String,
}

impl MessageVisitor {
    fn new() -> Self {
        Self {
            message: String::new(),
            fields: String::new(),
        }
    }

    fn finish(mut self) -> String {
        if self.message.is_empty() {
            return self.fields;
        }
        if !self.fields.is_empty() {
            self.message.push_str(" (");
            self.message.push_str(&self.fields);
            self.message.push(')');
        }
        self.message
    }

    fn push_kv(&mut self, name: &str, value: &str) {
        if !self.fields.is_empty() {
            self.fields.push_str(", ");
        }
        self.fields.push_str(name);
        self.fields.push('=');
        self.fields.push_str(value);
    }
}

impl Visit for MessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        let rendered = format!("{value:?}");
        if field.name() == "message" {
            self.message = rendered;
        } else {
            self.push_kv(field.name(), &rendered);
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            value.clone_into(&mut self.message);
        } else {
            self.push_kv(field.name(), value);
        }
    }
}

struct NotificationLayer {
    sink: Arc<LogSink>,
    min_level: Arc<AtomicU8>,
}

impl<S: Subscriber> tracing_subscriber::Layer<S> for NotificationLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        let level = match *meta.level() {
            Level::ERROR => LogLevel::Error,
            Level::WARN => LogLevel::Warn,
            Level::INFO => LogLevel::Info,
            Level::DEBUG => LogLevel::Debug,
            Level::TRACE => LogLevel::Trace,
        };
        if level_rank(level) > self.min_level.load(Ordering::Relaxed) {
            return;
        }
        let mut visitor = MessageVisitor::new();
        event.record(&mut visitor);
        let notification = LogNotification {
            level,
            target: meta.target().to_owned(),
            message: visitor.finish(),
        };
        self.sink.emit(&notification);
    }
}

/// Handle allowing runtime updates to both stderr `EnvFilter` and `rstrans/log` forwarding threshold.
///
/// Startup respects `RUST_LOG` if present; subsequent calls to [`LogController::set_level`]
/// replace the active filter directive with the configured `logging.level`.
pub(crate) struct LogController {
    reload_handle: Option<reload::Handle<EnvFilter, Registry>>,
    min_level: Arc<AtomicU8>,
}

impl fmt::Debug for LogController {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LogController")
            .field("min_level_rank", &self.min_level.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl LogController {
    /// Update the active log level for both stderr output and forwarded `rstrans/log` notifications.
    pub(crate) fn set_level(&self, level: LogLevel) {
        self.min_level.store(level_rank(level), Ordering::Relaxed);
        if let Some(handle) = self.reload_handle.as_ref()
            && let Err(err) = handle.reload(build_env_filter(level))
        {
            tracing::warn!(error = %err, "failed to reload tracing filter");
        }
    }
}

fn build_env_filter_directive(level: LogLevel) -> String {
    let d = level_directive(level);
    format!(
        "warn,rstrans_daemon={d},rstrans_engine={d},rstrans_cache={d},rstrans_extract={d},rstrans_markdown={d},rstrans_protocol={d}"
    )
}

fn build_env_filter(level: LogLevel) -> EnvFilter {
    EnvFilter::new(build_env_filter_directive(level))
}

fn level_rank(level: LogLevel) -> u8 {
    match level {
        LogLevel::Error => 1,
        LogLevel::Warn => 2,
        LogLevel::Info => 3,
        LogLevel::Debug => 4,
        LogLevel::Trace => 5,
    }
}

/// Convert a protocol [`LogLevel`] into a tracing filter directive string.
pub(crate) fn level_directive(level: LogLevel) -> &'static str {
    match level {
        LogLevel::Error => "error",
        LogLevel::Warn => "warn",
        LogLevel::Info => "info",
        LogLevel::Debug => "debug",
        LogLevel::Trace => "trace",
    }
}

/// Initialize global tracing strictly writing formatted logs to `stderr`.
///
/// Stdout is exclusively reserved for NDJSON JSON-RPC frames. Startup uses
/// `RUST_LOG` when set; otherwise it falls back to `level`.
pub(crate) fn init_tracing(level: LogLevel, sink: Arc<LogSink>) -> LogController {
    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| build_env_filter(level));
    let (filter_layer, reload_handle) = reload::Layer::new(env_filter);
    let min_level = Arc::new(AtomicU8::new(level_rank(level)));

    let fmt_layer = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_target(true);

    let notif_layer = NotificationLayer {
        sink,
        min_level: Arc::clone(&min_level),
    };

    let init_ok = tracing_subscriber::registry()
        .with(filter_layer)
        .with(fmt_layer)
        .with(notif_layer)
        .try_init()
        .is_ok();

    LogController {
        reload_handle: init_ok.then_some(reload_handle),
        min_level,
    }
}

#[cfg(test)]
mod tests {
    use super::{LogSink, MessageVisitor};
    use rstrans_protocol::config::LogLevel;
    use rstrans_protocol::types::LogNotification;
    use tokio::sync::mpsc;

    #[test]
    fn message_visitor_formats_message_and_fields() {
        let mut v1 = MessageVisitor::new();
        v1.message = "started".to_owned();
        assert_eq!(v1.finish(), "started");

        let mut v2 = MessageVisitor::new();
        v2.push_kv("port", "8080");
        v2.push_kv("ok", "true");
        assert_eq!(v2.finish(), "port=8080, ok=true");

        let mut v3 = MessageVisitor::new();
        v3.message = "synced".to_owned();
        v3.push_kv("count", "3");
        assert_eq!(v3.finish(), "synced (count=3)");
    }

    #[test]
    fn log_sink_forwards_drops_under_backpressure_and_detaches() {
        let sink = LogSink::new();
        let note = LogNotification {
            level: LogLevel::Info,
            target: "rstrans".to_owned(),
            message: "hello".to_owned(),
        };

        // Emitting while detached is a safe no-op.
        sink.emit(&note);

        let (tx, mut rx) = mpsc::channel(1);
        sink.attach(tx);
        sink.emit(&note);
        // Second emit exceeds channel capacity 1 and must drop without blocking.
        sink.emit(&note);

        let first = rx.try_recv().expect("first log notification");
        assert!(first.contains(r#""rstrans/log""#));
        assert!(first.contains("hello"));
        assert!(rx.try_recv().is_err());

        sink.detach();
        sink.emit(&note);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn env_filter_directive_scopes_debug_to_rstrans_crates() {
        let directive = super::build_env_filter_directive(LogLevel::Debug);
        assert!(directive.starts_with("warn,"));
        for krate in [
            "rstrans_daemon=debug",
            "rstrans_engine=debug",
            "rstrans_cache=debug",
            "rstrans_extract=debug",
            "rstrans_markdown=debug",
            "rstrans_protocol=debug",
        ] {
            assert!(
                directive.contains(krate),
                "missing directive {krate} in {directive}"
            );
        }
    }
}
