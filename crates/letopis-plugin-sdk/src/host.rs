//! The host's end of the pipe: a [`Connection`] to one plugin process.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;
use serde_json::{Map, Value};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::peer::{Dispatch, Ended, HostError, Peer, parse_params, to_value};
use crate::protocol::{
    CaptureAddParams, CaptureAddResult, CommandRunParams, CommandRunResult, Empty,
    InitializeParams, InitializeResult, JobRunParams, JobRunResult, LogParams, METHOD_CAPTURE_ADD,
    METHOD_COMMAND_RUN, METHOD_INITIALIZE, METHOD_JOB_RUN, METHOD_LOG, METHOD_NOTIFY,
    METHOD_SHUTDOWN, METHOD_TOOL_CALL, NotifyParams, RpcError, ToolCallParams, ToolCallResult,
};

/// What the host does when a plugin calls it.
#[async_trait]
pub trait HostHandler: Send + Sync + 'static {
    /// The plugin adds a capture.
    async fn capture_add(&self, params: CaptureAddParams) -> Result<CaptureAddResult, RpcError>;
    /// The plugin wants the user notified.
    async fn notify(&self, params: NotifyParams) -> Result<(), RpcError>;
    /// The plugin logged a line.
    async fn log(&self, params: LogParams);
}

struct HostDispatch(Arc<dyn HostHandler>);

#[async_trait]
impl Dispatch for HostDispatch {
    async fn request(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        match method {
            METHOD_CAPTURE_ADD => to_value(self.0.capture_add(parse_params(params)?).await?),
            METHOD_NOTIFY => {
                self.0.notify(parse_params(params)?).await?;
                to_value(Empty {})
            }
            METHOD_LOG => {
                self.0.log(parse_params(params)?).await;
                to_value(Empty {})
            }
            other => Err(RpcError::unknown_method(other)),
        }
    }

    async fn notification(&self, method: &str, params: Value) {
        if method == METHOD_LOG
            && let Ok(p) = parse_params::<LogParams>(params)
        {
            self.0.log(p).await;
        }
    }
}

/// A connection to one plugin process. Cheap to clone; every clone talks to the same plugin.
#[derive(Clone)]
pub struct Connection {
    peer: Peer,
}

impl Connection {
    /// Start talking over `reader` (the plugin's stdout) and `writer` (its stdin). Spawns the
    /// reader and writer tasks, so it needs a running tokio runtime. The connection ends when
    /// the plugin closes its side, sends an over-long line, or the writer fails.
    pub fn new<R, W>(reader: R, writer: W, handler: Arc<dyn HostHandler>) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (peer, _writer_task) = Peer::start(writer);
        let reader_peer = peer.clone();
        let dispatch: Arc<dyn Dispatch> = Arc::new(HostDispatch(handler));
        tokio::spawn(async move {
            let ended = reader_peer.read_loop(reader, dispatch).await;
            reader_peer.close(match ended {
                Ended::TooLong => HostError::Protocol("a line is longer than 1 MiB".into()),
                Ended::Eof | Ended::Shutdown => HostError::Closed,
            });
        });
        Self { peer }
    }

    /// Close the connection: pending calls fail with `Closed` and the reader ends.
    pub fn close(&self) {
        self.peer.close(HostError::Closed);
    }

    /// Resolves once the connection has closed: the plugin closed its stdout, sent an
    /// over-long line, or the connection was closed here.
    pub async fn closed(&self) {
        self.peer.closed().await;
    }

    /// Send any request and return its raw result.
    pub async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, HostError> {
        self.peer.call(method, params, Some(timeout)).await
    }

    async fn typed<P, T>(&self, method: &str, params: P, timeout: Duration) -> Result<T, HostError>
    where
        P: serde::Serialize,
        T: serde::de::DeserializeOwned,
    {
        let params =
            serde_json::to_value(params).map_err(|e| HostError::Protocol(e.to_string()))?;
        let result = self.request(method, params, timeout).await?;
        serde_json::from_value(result).map_err(|e| HostError::Protocol(e.to_string()))
    }

    /// `initialize`: hand the plugin its config, secrets and data dir.
    pub async fn initialize(
        &self,
        params: InitializeParams,
        timeout: Duration,
    ) -> Result<InitializeResult, HostError> {
        self.typed(METHOD_INITIALIZE, params, timeout).await
    }

    /// `job.run`: returns the job's summary.
    pub async fn run_job(
        &self,
        job: &str,
        now: Timestamp,
        timeout: Duration,
    ) -> Result<String, HostError> {
        let params = JobRunParams {
            job: job.into(),
            now,
        };
        let r: JobRunResult = self.typed(METHOD_JOB_RUN, params, timeout).await?;
        Ok(r.summary)
    }

    /// `tool.call`: returns the tool's text.
    pub async fn call_tool(
        &self,
        tool: &str,
        args: Map<String, Value>,
        timeout: Duration,
    ) -> Result<String, HostError> {
        let params = ToolCallParams {
            tool: tool.into(),
            args,
        };
        let r: ToolCallResult = self.typed(METHOD_TOOL_CALL, params, timeout).await?;
        Ok(r.text)
    }

    /// `command.run`: returns the output to show the user.
    pub async fn run_command(
        &self,
        command: &str,
        args: Vec<String>,
        timeout: Duration,
    ) -> Result<String, HostError> {
        let params = CommandRunParams {
            command: command.into(),
            args,
        };
        let r: CommandRunResult = self.typed(METHOD_COMMAND_RUN, params, timeout).await?;
        Ok(r.output)
    }

    /// `shutdown`: the plugin answers, then stops.
    pub async fn shutdown(&self, timeout: Duration) -> Result<(), HostError> {
        let _: Empty = self.typed(METHOD_SHUTDOWN, Empty {}, timeout).await?;
        Ok(())
    }
}
