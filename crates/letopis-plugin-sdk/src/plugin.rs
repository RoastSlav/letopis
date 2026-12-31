//! The plugin's end of the pipe: the [`Plugin`] trait and [`serve`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::RwLock;

use crate::peer::{
    Dispatch, Ended, HostError, MAX_QUEUED_BYTES, Peer, parse_params, parse_params_redacted,
    to_value,
};
use crate::protocol::{
    CaptureAddParams, CaptureAddResult, CommandRunParams, CommandRunResult, InitializeParams,
    InitializeResult, JobRunParams, JobRunResult, LogLevel, LogParams, METHOD_CAPTURE_ADD,
    METHOD_COMMAND_RUN, METHOD_INITIALIZE, METHOD_JOB_RUN, METHOD_LOG, METHOD_NOTIFY,
    METHOD_SHUTDOWN, METHOD_TOOL_CALL, NotifyParams, PROTOCOL_VERSION, RpcError, ToolCallParams,
    ToolCallResult,
};

/// What a plugin answers to `initialize`.
pub type Info = InitializeResult;
/// A plugin handler's error: a JSON-RPC code and message.
pub type PluginError = RpcError;

/// Why [`serve`] ended abnormally.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// The host broke the protocol (for example a line over 1 MiB).
    #[error("protocol error: {0}")]
    Protocol(String),
}

/// The plugin's handle on the host: capture, notify and log.
#[derive(Clone)]
pub struct HostHandle {
    peer: Peer,
}

impl HostHandle {
    /// `capture.add`: add a capture; the same `key` twice is a duplicate.
    pub async fn capture(
        &self,
        key: &str,
        text: &str,
        said_at: Option<Timestamp>,
    ) -> Result<CaptureAddResult, HostError> {
        let params = CaptureAddParams {
            key: key.into(),
            text: text.into(),
            said_at,
        };
        let value = self
            .peer
            .call(METHOD_CAPTURE_ADD, to_value(params)?, None)
            .await?;
        serde_json::from_value(value).map_err(|e| HostError::Protocol(e.to_string()))
    }

    /// `notify`: ask the host to push `text` to the user.
    pub async fn notify(&self, text: &str) -> Result<(), HostError> {
        let params = to_value(NotifyParams { text: text.into() })?;
        self.peer.call(METHOD_NOTIFY, params, None).await?;
        Ok(())
    }

    /// `log`: a fire-and-forget notification; dropped if the connection is closed.
    pub fn log(&self, level: LogLevel, message: &str) {
        let params = LogParams {
            level,
            message: message.into(),
        };
        if let Ok(value) = to_value(params) {
            let _ = self.peer.notify(METHOD_LOG, value);
        }
    }
}

impl From<RpcError> for HostError {
    fn from(e: RpcError) -> Self {
        HostError::Protocol(e.message)
    }
}

/// A plugin written in Rust. Implement it and pass it to [`serve`] or [`serve_stdio`].
#[async_trait]
pub trait Plugin: Send + Sync + 'static {
    /// Called once, first. Keep `host` to call the host later.
    async fn initialize(
        &mut self,
        init: InitializeParams,
        host: HostHandle,
    ) -> Result<Info, PluginError>;

    /// Run the named job; return a one-line summary.
    async fn run_job(&self, job: &str, now: Timestamp) -> Result<String, PluginError> {
        let _ = now;
        Err(PluginError::failure(format!("unknown job `{job}`")))
    }

    /// Call the named read-only tool; return its text.
    async fn call_tool(&self, tool: &str, args: Map<String, Value>) -> Result<String, PluginError> {
        let _ = args;
        Err(PluginError::failure(format!("unknown tool `{tool}`")))
    }

    /// Run the named chat command; return the text to show.
    async fn run_command(&self, command: &str, args: Vec<String>) -> Result<String, PluginError> {
        let _ = args;
        Err(PluginError::failure(format!("unknown command `{command}`")))
    }
}

struct PluginDispatch<P> {
    plugin: RwLock<P>,
    host: HostHandle,
    initialized: AtomicBool,
}

#[async_trait]
impl<P: Plugin> Dispatch for PluginDispatch<P> {
    async fn request(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        match method {
            METHOD_SHUTDOWN => return Ok(json!({})),
            METHOD_INITIALIZE => return self.initialize(params).await,
            METHOD_JOB_RUN | METHOD_TOOL_CALL | METHOD_COMMAND_RUN => {}
            other => return Err(RpcError::unknown_method(other)),
        }
        if !self.initialized.load(Ordering::Acquire) {
            return Err(RpcError::failure("not initialized"));
        }
        let plugin = self.plugin.read().await;
        match method {
            METHOD_JOB_RUN => {
                let p: JobRunParams = parse_params(params)?;
                let summary = plugin.run_job(&p.job, p.now).await?;
                to_value(JobRunResult { summary })
            }
            METHOD_TOOL_CALL => {
                let p: ToolCallParams = parse_params(params)?;
                let text = plugin.call_tool(&p.tool, p.args).await?;
                to_value(ToolCallResult { text })
            }
            _ => {
                let p: CommandRunParams = parse_params(params)?;
                let output = plugin.run_command(&p.command, p.args).await?;
                to_value(CommandRunResult { output })
            }
        }
    }

    async fn notification(&self, _method: &str, _params: Value) {}
}

impl<P: Plugin> PluginDispatch<P> {
    async fn initialize(&self, params: Value) -> Result<Value, RpcError> {
        let p: InitializeParams = parse_params_redacted(params)?;
        if p.protocol != PROTOCOL_VERSION {
            return Err(RpcError::failure(format!(
                "unsupported protocol {}",
                p.protocol
            )));
        }
        let mut plugin = self.plugin.write().await;
        if self.initialized.load(Ordering::Acquire) {
            return Err(RpcError::failure("already initialized"));
        }
        let info = plugin.initialize(p, self.host.clone()).await?;
        self.initialized.store(true, Ordering::Release);
        to_value(info)
    }
}

/// Run `plugin` over `reader` (the host's requests) and `writer` (answers and calls to the
/// host) until the host sends `shutdown` (answered and flushed first), closes the pipe
/// (`Ok`), or sends a line over 1 MiB ([`ServeError::Protocol`]).
pub async fn serve<P, R, W>(plugin: P, reader: R, writer: W) -> Result<(), ServeError>
where
    P: Plugin,
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    serve_with(plugin, reader, writer, MAX_QUEUED_BYTES, WRITER_DRAIN).await
}

/// How long [`serve`] waits for the writer to flush after the connection ends. A host that
/// stopped reading leaves the writer stuck on a full pipe; it is aborted after this.
const WRITER_DRAIN: Duration = Duration::from_secs(5);

async fn serve_with<P, R, W>(
    plugin: P,
    reader: R,
    writer: W,
    queue_limit: usize,
    drain: Duration,
) -> Result<(), ServeError>
where
    P: Plugin,
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (peer, mut writer_task) = Peer::start_with_limit(writer, queue_limit);
    let dispatch = Arc::new(PluginDispatch {
        plugin: RwLock::new(plugin),
        host: HostHandle { peer: peer.clone() },
        initialized: AtomicBool::new(false),
    });
    let ended = peer.read_loop(reader, dispatch).await;
    // A close the peer made itself (a full outgoing queue) is a protocol failure, even
    // though the read loop only saw its shutdown signal.
    let own_close = peer.close_reason();
    let (reason, result) = match ended {
        _ if matches!(own_close, Some(HostError::Protocol(_))) => {
            let msg = match own_close {
                Some(HostError::Protocol(m)) => m,
                _ => String::new(),
            };
            (
                HostError::Protocol(msg.clone()),
                Err(ServeError::Protocol(msg)),
            )
        }
        Ended::TooLong => {
            let msg = "a line is longer than 1 MiB".to_string();
            (
                HostError::Protocol(msg.clone()),
                Err(ServeError::Protocol(msg)),
            )
        }
        Ended::Eof | Ended::Shutdown => (HostError::Closed, Ok(())),
    };
    peer.close(reason);
    if tokio::time::timeout(drain, &mut writer_task).await.is_err() {
        writer_task.abort();
    }
    result
}

/// [`serve`] over the process's stdin and stdout. Stdin is read on a blocking thread, so a
/// plugin `main` should end with `Runtime::shutdown_background` (or exit the process) rather
/// than wait for the runtime to drop; see the echo plugin.
pub async fn serve_stdio<P: Plugin>(plugin: P) -> Result<(), ServeError> {
    serve(plugin, tokio::io::stdin(), tokio::io::stdout()).await
}

#[cfg(test)]
#[path = "plugin_tests.rs"]
mod tests;
