//! JSON-RPC 2.0 framing, identifiers, notifications, and method constants.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::ProtocolError;

/// JSON-RPC protocol version used by all messages.
pub const JSONRPC_VERSION: &str = "2.0";

/// JSON-RPC method names and notification names.
pub mod methods {
    /// Health check request.
    pub const SYSTEM_PING: &str = "system/ping";
    /// Graceful daemon shutdown request.
    pub const SYSTEM_SHUTDOWN: &str = "system/shutdown";
    /// Replace active runtime configuration.
    pub const CONFIG_UPDATE: &str = "config/update";
    /// Synchronize full document text and version.
    pub const DOC_SYNC: &str = "doc/sync";
    /// Remove a closed document from memory.
    pub const DOC_CLOSE: &str = "doc/close";
    /// Translate content under hover cursor or selection.
    pub const TRANSLATE_HOVER: &str = "translate/hover";
    /// Translate visible comment blocks for browse mode.
    pub const TRANSLATE_VIEWPORT: &str = "translate/viewport";
    /// Translate comment or selection for in-place replacement.
    pub const TRANSLATE_REPLACE: &str = "translate/replace";
    /// Generate English identifier candidates in configured naming styles.
    pub const TRANSLATE_VAR_NAME: &str = "translate/varName";
    /// Translate arbitrary text directly.
    pub const TRANSLATE_TEXT: &str = "translate/text";
    /// Render Markdown blocks incrementally with optional translations.
    pub const MARKDOWN_RENDER: &str = "markdown/render";
    /// Return cache and history statistics.
    pub const CACHE_STATS: &str = "cache/stats";
    /// Clear translation cache entries.
    pub const CACHE_CLEAR: &str = "cache/clear";
    /// Query translation history entries.
    pub const HISTORY_LIST: &str = "history/list";
    /// Clear translation history entries.
    pub const HISTORY_CLEAR: &str = "history/clear";
    /// Return current status and circuit-breaker state for providers.
    pub const PROVIDER_STATUS: &str = "provider/status";
    /// Reset circuit breakers for providers.
    pub const PROVIDER_RESET_BREAKERS: &str = "provider/resetBreakers";
    /// Run a connectivity probe against configured providers.
    pub const PROVIDER_TEST: &str = "provider/test";

    /// Notification cancelling an in-flight request by ID.
    pub const CANCEL_REQUEST: &str = "$/cancelRequest";
    /// Server-to-client notification reporting provider status changes.
    pub const STATUS: &str = "rstrans/status";
    /// Server-to-client notification streaming structured log lines.
    pub const LOG: &str = "rstrans/log";
}

/// JSON-RPC request identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    /// Numeric request ID.
    Number(i64),
    /// String request ID.
    String(String),
}

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(value) => write!(f, "{value}"),
            Self::String(value) => f.write_str(value),
        }
    }
}

/// JSON-RPC 2.0 request envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcRequest {
    /// Protocol version string (must be `"2.0"`).
    pub jsonrpc: String,
    /// Unique request identifier echoed in the response.
    pub id: RequestId,
    /// Target RPC method name.
    pub method: String,
    /// JSON method parameters.
    #[serde(default)]
    pub params: Value,
}

impl RpcRequest {
    /// Construct a new JSON-RPC 2.0 request.
    pub fn new(id: RequestId, method: impl Into<String>, params: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id,
            method: method.into(),
            params,
        }
    }
}

/// JSON-RPC 2.0 error object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    /// Machine-readable error code.
    pub code: i32,
    /// Human-readable error message.
    pub message: String,
    /// Optional structured error details.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    /// Construct an error without additional payload data.
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    /// Construct an error with structured payload data.
    pub fn with_data(code: i32, message: impl Into<String>, data: Value) -> Self {
        Self {
            code,
            message: message.into(),
            data: Some(data),
        }
    }
}

/// JSON-RPC 2.0 response envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcResponse {
    /// Protocol version string (always `"2.0"`).
    pub jsonrpc: String,
    /// Request identifier echoed back, or `None` for parse/invalid-request errors.
    pub id: Option<RequestId>,
    /// Successful result payload when `error` is absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// Error object when `result` is absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl RpcResponse {
    /// Construct a successful JSON-RPC response from a JSON value.
    pub fn ok(id: RequestId, result: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: Some(id),
            result: Some(result),
            error: None,
        }
    }

    /// Serialize a typed payload into a successful JSON-RPC response.
    pub fn try_ok<T: Serialize>(id: RequestId, result: &T) -> Result<Self, serde_json::Error> {
        Ok(Self::ok(id, serde_json::to_value(result)?))
    }

    /// Construct an error JSON-RPC response with an optional request ID.
    pub fn err(id: Option<RequestId>, error: RpcError) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id,
            result: None,
            error: Some(error),
        }
    }

    /// Construct an error JSON-RPC response tied to a specific request ID.
    pub fn error_for(id: RequestId, error: RpcError) -> Self {
        Self::err(Some(id), error)
    }
}

/// JSON-RPC 2.0 notification envelope (no `id`, no response expected).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcNotification {
    /// Protocol version string (always `"2.0"`).
    pub jsonrpc: String,
    /// Notification method name.
    pub method: String,
    /// JSON notification parameters.
    #[serde(default)]
    pub params: Value,
}

impl RpcNotification {
    /// Construct a new JSON-RPC 2.0 notification from a JSON value.
    pub fn new(method: impl Into<String>, params: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            method: method.into(),
            params,
        }
    }

    /// Serialize a typed payload into a new JSON-RPC 2.0 notification.
    pub fn try_new<T: Serialize>(
        method: impl Into<String>,
        params: &T,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self::new(method, serde_json::to_value(params)?))
    }
}

/// Parsed incoming NDJSON message from the client.
#[derive(Debug, Clone, PartialEq)]
pub enum IncomingMessage {
    /// Request expecting a matching [`RpcResponse`].
    Request(RpcRequest),
    /// Fire-and-forget notification with no response.
    Notification(RpcNotification),
}

impl IncomingMessage {
    /// Parse a single NDJSON line into a validated JSON-RPC request or notification.
    pub fn parse_line(line: &str) -> Result<Self, ProtocolError> {
        let value: Value = serde_json::from_str(line)?;
        let Some(object) = value.as_object() else {
            return Err(ProtocolError::InvalidMessage(
                "expected a JSON object".to_owned(),
            ));
        };

        let Some(version_val) = object.get("jsonrpc") else {
            return Err(ProtocolError::MissingField("jsonrpc"));
        };
        let Some(version) = version_val.as_str() else {
            return Err(ProtocolError::InvalidMessage(
                "jsonrpc field must be a string".to_owned(),
            ));
        };
        if version != JSONRPC_VERSION {
            return Err(ProtocolError::InvalidVersion {
                expected: JSONRPC_VERSION,
                found: version.to_owned(),
            });
        }

        if !object.contains_key("method") {
            return Err(ProtocolError::MissingField("method"));
        }
        if !object.get("method").is_some_and(Value::is_string) {
            return Err(ProtocolError::InvalidMessage(
                "method field must be a string".to_owned(),
            ));
        }

        match object.get("id") {
            Some(Value::Null) | None => {
                let notification: RpcNotification = serde_json::from_value(value)?;
                Ok(Self::Notification(notification))
            }
            Some(Value::Number(_) | Value::String(_)) => {
                let request: RpcRequest = serde_json::from_value(value)?;
                Ok(Self::Request(request))
            }
            Some(_) => Err(ProtocolError::InvalidMessage(
                "id field must be a number, string, or null".to_owned(),
            )),
        }
    }
}

/// Parameters for the `$/cancelRequest` notification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelParams {
    /// Request identifier to cancel.
    pub id: RequestId,
}
