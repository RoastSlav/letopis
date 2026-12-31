//! Wire types: the JSON-RPC envelope and the params/results of every method.

use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The protocol version this SDK speaks.
pub const PROTOCOL_VERSION: u32 = 1;
/// The longest allowed line, in bytes.
pub const MAX_LINE_BYTES: usize = 1024 * 1024;
/// JSON-RPC error code: invalid request.
pub const CODE_INVALID_REQUEST: i64 = -32600;
/// JSON-RPC error code: unknown method.
pub const CODE_UNKNOWN_METHOD: i64 = -32601;
/// JSON-RPC error code: bad params.
pub const CODE_BAD_PARAMS: i64 = -32602;
/// JSON-RPC error code: plugin or host failure.
pub const CODE_FAILURE: i64 = -32000;

/// Method name: host to plugin, start-up.
pub const METHOD_INITIALIZE: &str = "initialize";
/// Method name: host to plugin, run a job.
pub const METHOD_JOB_RUN: &str = "job.run";
/// Method name: host to plugin, call a tool.
pub const METHOD_TOOL_CALL: &str = "tool.call";
/// Method name: host to plugin, run a command.
pub const METHOD_COMMAND_RUN: &str = "command.run";
/// Method name: host to plugin, stop.
pub const METHOD_SHUTDOWN: &str = "shutdown";
/// Method name: plugin to host, add a capture.
pub const METHOD_CAPTURE_ADD: &str = "capture.add";
/// Method name: plugin to host, notify the user.
pub const METHOD_NOTIFY: &str = "notify";
/// Method name: plugin to host, log notification.
pub const METHOD_LOG: &str = "log";

/// A request id (a counter).
pub type RequestId = u64;

/// A JSON-RPC request; without an `id` it is a notification.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// Always `"2.0"`.
    pub jsonrpc: String,
    /// Absent for notifications.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<RequestId>,
    /// The method name.
    pub method: String,
    /// The params object.
    #[serde(default)]
    pub params: Value,
}

impl std::fmt::Debug for Request {
    /// The params of `initialize` carry secrets and are never printed.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut d = f.debug_struct("Request");
        d.field("jsonrpc", &self.jsonrpc)
            .field("id", &self.id)
            .field("method", &self.method);
        if self.method == METHOD_INITIALIZE {
            d.field("params", &"<redacted>");
        } else {
            d.field("params", &self.params);
        }
        d.finish()
    }
}

impl Request {
    /// A request with an id.
    pub fn new(id: RequestId, method: &str, params: Value) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id: Some(id),
            method: method.into(),
            params,
        }
    }

    /// A notification (no id, no answer).
    pub fn notification(method: &str, params: Value) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id: None,
            method: method.into(),
            params,
        }
    }
}

/// A JSON-RPC error object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    /// One of the `CODE_*` constants.
    pub code: i64,
    /// A human-readable message.
    pub message: String,
}

/// A JSON-RPC response: exactly one of `result` and `error`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    /// Always `"2.0"`.
    pub jsonrpc: String,
    /// The id of the request answered.
    pub id: RequestId,
    /// The result, on success.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// The error, on failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl Response {
    /// A success response.
    pub fn ok(id: RequestId, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            result: Some(result),
            error: None,
        }
    }

    /// An error response.
    pub fn err(id: RequestId, code: i64, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            result: None,
            error: Some(RpcError {
                code,
                message: message.into(),
            }),
        }
    }
}

/// Params of `initialize`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct InitializeParams {
    /// The protocol version (1).
    pub protocol: u32,
    /// The plugin's name from its manifest.
    pub plugin: String,
    /// The plugin's configuration object.
    pub config: Map<String, Value>,
    /// Declared secrets by name.
    pub secrets: BTreeMap<String, String>,
    /// Absolute path of the plugin's data directory.
    pub data_dir: String,
    /// The user's IANA time zone.
    pub time_zone: String,
    /// The host's current time.
    pub now: Timestamp,
}

impl std::fmt::Debug for InitializeParams {
    /// Shows the secret names only, never their values.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InitializeParams")
            .field("protocol", &self.protocol)
            .field("plugin", &self.plugin)
            .field("config", &self.config)
            .field("secrets", &self.secrets.keys().collect::<Vec<_>>())
            .field("data_dir", &self.data_dir)
            .field("time_zone", &self.time_zone)
            .field("now", &self.now)
            .finish()
    }
}

/// Result of `initialize`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InitializeResult {
    /// The plugin's name.
    pub name: String,
    /// The plugin's version.
    pub version: String,
}

/// Params of `job.run`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobRunParams {
    /// The job's name.
    pub job: String,
    /// The host's current time.
    pub now: Timestamp,
}

/// Result of `job.run`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobRunResult {
    /// A one-line summary of what the run did.
    pub summary: String,
}

/// Params of `tool.call`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallParams {
    /// The tool's name.
    pub tool: String,
    /// The arguments object.
    pub args: Map<String, Value>,
}

/// Result of `tool.call`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallResult {
    /// The tool's text answer.
    pub text: String,
}

/// Params of `command.run`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandRunParams {
    /// The command's name.
    pub command: String,
    /// The words after the command.
    pub args: Vec<String>,
}

/// Result of `command.run`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandRunResult {
    /// The text to show the user.
    pub output: String,
}

/// Params of `capture.add`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaptureAddParams {
    /// A stable key; the same key twice is a duplicate.
    pub key: String,
    /// The capture text.
    pub text: String,
    /// When it was said, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub said_at: Option<Timestamp>,
}

/// Result of `capture.add`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaptureAddResult {
    /// An opaque capture id.
    pub capture: String,
    /// True when the key was already captured.
    pub duplicate: bool,
}

/// Params of `notify`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NotifyParams {
    /// The text to push to the user.
    pub text: String,
}

/// Log severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    /// An error.
    Error,
    /// A warning.
    Warn,
    /// Information.
    Info,
    /// Debug detail.
    Debug,
}

/// Params of the `log` notification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogParams {
    /// The severity.
    pub level: LogLevel,
    /// The message.
    pub message: String,
}

/// The empty result of `notify` and `shutdown`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Empty {}
