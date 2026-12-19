//! Stderr-only tracing initialization and optional `rstrans/log` notification forwarding.

use std::fmt;
use std::sync::{Arc, Mutex};

use rstrans_protocol::config::LogLevel;
use rstrans_protocol::rpc::{RpcNotification, methods};
use rstrans_protocol::types::LogNotification;
use tokio::sync::mpsc;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;

/// Shared handle allowing the tracing layer to forward log events over the
/// serialized NDJSON stdout channel once the writer task has started.
#[derive(Debug, Default)]
pub(crate) struct LogSink {
    tx: Mutex<Option<mpsc::UnboundedSender<String>>>,
}

impl LogSink {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub(crate) fn attach(&self, tx: mpsc::UnboundedSender<String>) {
        if let Ok(mut guard) = self.tx.lock() {
            *guard = Some(tx);
        }
    }

    pub(crate) fn detach(&self) {
        if let Ok(mut guard) = self.tx.lock() {
            *guard = None;
        }
    }

    fn emit(&self, notification: &LogNotification) {
        let sender = self.tx.lock().ok().and_then(|guard| guard.clone());
        let Some(tx) = sender else {
            return;
        };
        if let Ok(envelope) = RpcNotification::try_new(methods::LOG, notification)
            && let Ok(line) = serde_json::to_string(&envelope)
        {
            let _ = tx.send(line);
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
        // Forward warnings and errors (and info lifecycle events) without flooding stdout.
        if !matches!(level, LogLevel::Error | LogLevel::Warn | LogLevel::Info) {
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
/// Stdout is exclusively reserved for NDJSON JSON-RPC frames.
pub(crate) fn init_tracing(level: LogLevel, sink: Arc<LogSink>) {
    let default_filter = level_directive(level);
    let env_filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_filter));

    let fmt_layer = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_target(true);

    let notif_layer = NotificationLayer { sink };

    let _ = tracing_subscriber::registry()
        .with(env_filter)
        .with(fmt_layer)
        .with(notif_layer)
        .try_init();
}
