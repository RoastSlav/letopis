//! The JSON-RPC peer shared by both ends: one writer task, pending requests matched by
//! id, a capped line reader, and per-request dispatch tasks.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use async_trait::async_trait;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::protocol::{
    CODE_BAD_PARAMS, CODE_FAILURE, CODE_INVALID_REQUEST, CODE_UNKNOWN_METHOD, MAX_LINE_BYTES,
    METHOD_SHUTDOWN, Request, RequestId, Response, RpcError,
};

/// Why a call to the other end failed.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum HostError {
    /// No answer within the given time.
    #[error("timed out")]
    Timeout,
    /// The connection is closed.
    #[error("connection closed")]
    Closed,
    /// The other end answered with a JSON-RPC error.
    #[error("remote error {code}: {message}")]
    Remote {
        /// The JSON-RPC error code.
        code: i64,
        /// The message.
        message: String,
    },
    /// The other end broke the protocol (for example a line over 1 MiB).
    #[error("protocol error: {0}")]
    Protocol(String),
}

impl RpcError {
    /// An error with an explicit code.
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// A failure (`-32000`) with a message.
    pub fn failure(message: impl Into<String>) -> Self {
        Self::new(CODE_FAILURE, message)
    }

    /// Bad params (`-32602`).
    pub fn bad_params(message: impl Into<String>) -> Self {
        Self::new(CODE_BAD_PARAMS, message)
    }

    /// Unknown method (`-32601`).
    pub fn unknown_method(method: &str) -> Self {
        Self::new(CODE_UNKNOWN_METHOD, format!("unknown method `{method}`"))
    }
}

impl From<HostError> for RpcError {
    fn from(e: HostError) -> Self {
        match e {
            HostError::Remote { code, message } => Self::new(code, message),
            other => Self::failure(other.to_string()),
        }
    }
}

/// How many incoming requests may run at once on one connection.
pub(crate) const MAX_IN_FLIGHT: usize = 64;
/// How many bytes may wait in the outgoing queue before the connection is closed.
pub(crate) const MAX_QUEUED_BYTES: usize = 128 * 1024 * 1024;

/// Parse a request's params; a missing (`null`) params value is bad params.
pub(crate) fn parse_params<T: DeserializeOwned>(params: Value) -> Result<T, RpcError> {
    parse_params_with(params, |e| e.to_string())
}

/// Like [`parse_params`] but the message never quotes a value (for params holding secrets).
pub(crate) fn parse_params_redacted<T: DeserializeOwned>(params: Value) -> Result<T, RpcError> {
    parse_params_with(params, |_| "params do not match".into())
}

fn parse_params_with<T: DeserializeOwned>(
    params: Value,
    message: fn(&serde_json::Error) -> String,
) -> Result<T, RpcError> {
    if params.is_null() {
        return Err(RpcError::bad_params("params are missing"));
    }
    serde_json::from_value(params).map_err(|e| RpcError::bad_params(message(&e)))
}

/// Serialise a result value.
pub(crate) fn to_value<T: Serialize>(value: T) -> Result<Value, RpcError> {
    serde_json::to_value(value).map_err(|e| RpcError::failure(e.to_string()))
}

/// Answers the other end's requests and notifications.
#[async_trait]
pub(crate) trait Dispatch: Send + Sync + 'static {
    async fn request(&self, method: &str, params: Value) -> Result<Value, RpcError>;
    async fn notification(&self, method: &str, params: Value);
}

enum Outgoing {
    /// A line (without the newline) and an optional "flushed" acknowledgement.
    Line(String, Option<oneshot::Sender<()>>),
    Close,
}

type Pending = oneshot::Sender<Result<Value, HostError>>;

struct State {
    pending: HashMap<RequestId, Pending>,
    closed: bool,
    /// Why the connection closed, once it has.
    reason: Option<HostError>,
}

struct Inner {
    out: mpsc::UnboundedSender<Outgoing>,
    queued: AtomicUsize,
    queue_limit: usize,
    in_flight: Arc<Semaphore>,
    state: Mutex<State>,
    next_id: AtomicU64,
    shutdown: Notify,
    closed: tokio::sync::watch::Sender<bool>,
}

/// One end of the pipe: sends requests, notifications and responses.
#[derive(Clone)]
pub(crate) struct Peer(Arc<Inner>);

/// Why the read loop stopped.
pub(crate) enum Ended {
    Eof,
    Shutdown,
    TooLong,
}

impl Peer {
    /// Start the writer task over `writer`.
    pub(crate) fn start<W>(writer: W) -> (Peer, JoinHandle<()>)
    where
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::start_with_limit(writer, MAX_QUEUED_BYTES)
    }

    /// [`Peer::start`] with an explicit outgoing-queue limit in bytes.
    pub(crate) fn start_with_limit<W>(writer: W, queue_limit: usize) -> (Peer, JoinHandle<()>)
    where
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (out, rx) = mpsc::unbounded_channel();
        let inner = Arc::new(Inner {
            out,
            queued: AtomicUsize::new(0),
            queue_limit,
            in_flight: Arc::new(Semaphore::new(MAX_IN_FLIGHT)),
            state: Mutex::new(State {
                pending: HashMap::new(),
                closed: false,
                reason: None,
            }),
            next_id: AtomicU64::new(1),
            shutdown: Notify::new(),
            closed: tokio::sync::watch::channel(false).0,
        });
        let task = tokio::spawn(write_loop(writer, rx, Arc::downgrade(&inner)));
        (Peer(inner), task)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn send<T: Serialize>(
        &self,
        message: &T,
        ack: Option<oneshot::Sender<()>>,
    ) -> Result<(), HostError> {
        let line =
            serde_json::to_string(message).map_err(|e| HostError::Protocol(e.to_string()))?;
        if self.state().closed {
            return Err(HostError::Closed);
        }
        let len = line.len();
        let before = self.0.queued.fetch_add(len, Ordering::AcqRel);
        if before + len > self.0.queue_limit {
            self.0.queued.fetch_sub(len, Ordering::AcqRel);
            let reason = HostError::Protocol("outgoing queue full".into());
            self.close(reason.clone());
            return Err(reason);
        }
        if self.0.out.send(Outgoing::Line(line, ack)).is_err() {
            self.0.queued.fetch_sub(len, Ordering::AcqRel);
            return Err(HostError::Closed);
        }
        Ok(())
    }

    /// Send a notification.
    pub(crate) fn notify(&self, method: &str, params: Value) -> Result<(), HostError> {
        self.send(&Request::notification(method, params), None)
    }

    /// Send a request and wait for its answer, for at most `timeout` when given.
    pub(crate) async fn call(
        &self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, HostError> {
        let id = self.0.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut st = self.state();
            if st.closed {
                return Err(HostError::Closed);
            }
            st.pending.insert(id, tx);
        }
        if let Err(e) = self.send(&Request::new(id, method, params), None) {
            self.state().pending.remove(&id);
            return Err(e);
        }
        let _guard = PendingGuard {
            peer: self.clone(),
            id,
        };
        let wait = async { rx.await.unwrap_or(Err(HostError::Closed)) };
        match timeout {
            Some(d) => tokio::time::timeout(d, wait)
                .await
                .unwrap_or(Err(HostError::Timeout)),
            None => wait.await,
        }
    }

    /// Close the connection: fail every pending call with `reason`, then stop the writer
    /// once it has written what is already queued.
    pub(crate) fn close(&self, reason: HostError) {
        let pending = {
            let mut st = self.state();
            if st.closed {
                return;
            }
            st.closed = true;
            st.reason = Some(reason.clone());
            std::mem::take(&mut st.pending)
        };
        for (_, tx) in pending {
            let _ = tx.send(Err(reason.clone()));
        }
        let _ = self.0.out.send(Outgoing::Close);
        self.0.shutdown.notify_one();
        self.0.closed.send_replace(true);
    }

    /// Resolves once the connection is closed (for any reason).
    pub(crate) async fn closed(&self) {
        let mut rx = self.0.closed.subscribe();
        while !*rx.borrow_and_update() {
            if rx.changed().await.is_err() {
                return;
            }
        }
    }

    /// Why the connection closed, or `None` while it is open.
    pub(crate) fn close_reason(&self) -> Option<HostError> {
        self.state().reason.clone()
    }

    fn resolve(&self, resp: Response) {
        let Some(tx) = self.state().pending.remove(&resp.id) else {
            return;
        };
        let answer = match (resp.error, resp.result) {
            (Some(e), _) => Err(HostError::Remote {
                code: e.code,
                message: e.message,
            }),
            (None, result) => Ok(result.unwrap_or(Value::Null)),
        };
        let _ = tx.send(answer);
    }

    /// Read lines until the end, a `shutdown` was answered, or a line is too long.
    pub(crate) async fn read_loop<R>(&self, reader: R, dispatch: Arc<dyn Dispatch>) -> Ended
    where
        R: AsyncRead + Unpin,
    {
        let mut reader = BufReader::new(reader);
        let mut buf = Vec::new();
        loop {
            let next = tokio::select! {
                r = read_line(&mut reader, &mut buf) => r,
                () = self.0.shutdown.notified() => return Ended::Shutdown,
            };
            match next {
                Ok(ReadLine::Line) => self.handle_line(&buf, &dispatch),
                Ok(ReadLine::TooLong) => return Ended::TooLong,
                Ok(ReadLine::Eof) | Err(_) => return Ended::Eof,
            }
        }
    }

    fn handle_line(&self, line: &[u8], dispatch: &Arc<dyn Dispatch>) {
        let Ok(value) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        if value.get("method").is_none() {
            if let Ok(resp) = serde_json::from_value::<Response>(value) {
                self.resolve(resp);
            }
            return;
        }
        let id = value.get("id").and_then(Value::as_u64);
        let Ok(req) = serde_json::from_value::<Request>(value) else {
            if let Some(id) = id {
                let _ = self.send(
                    &Response::err(id, CODE_INVALID_REQUEST, "invalid request"),
                    None,
                );
            }
            return;
        };
        // Never wait for a permit here: the loop must keep reading responses, or a plugin
        // calling the host while answering a job would deadlock.
        let Ok(permit) = self.0.in_flight.clone().try_acquire_owned() else {
            if let Some(id) = req.id {
                let _ = self.send(
                    &Response::err(id, CODE_FAILURE, "too many requests in flight"),
                    None,
                );
            }
            return;
        };
        let peer = self.clone();
        let dispatch = dispatch.clone();
        tokio::spawn(async move {
            let _permit: OwnedSemaphorePermit = permit;
            match req.id {
                None => dispatch.notification(&req.method, req.params).await,
                Some(id) => peer.respond(id, &req.method, req.params, &*dispatch).await,
            }
        });
    }

    async fn respond(&self, id: RequestId, method: &str, params: Value, dispatch: &dyn Dispatch) {
        let result = dispatch.request(method, params).await;
        let shutting_down = method == METHOD_SHUTDOWN && result.is_ok();
        let resp = match result {
            Ok(v) => Response::ok(id, v),
            Err(e) => Response::err(id, e.code, e.message),
        };
        let (ack_tx, ack_rx) = oneshot::channel();
        let ack = shutting_down.then_some(ack_tx);
        if self.send(&resp, ack).is_ok() && shutting_down {
            let _ = ack_rx.await;
        }
        if shutting_down {
            self.0.shutdown.notify_one();
        }
    }
}

async fn write_loop<W>(mut writer: W, mut rx: mpsc::UnboundedReceiver<Outgoing>, peer: Weak<Inner>)
where
    W: AsyncWrite + Unpin,
{
    while let Some(msg) = rx.recv().await {
        let Outgoing::Line(mut line, ack) = msg else {
            break;
        };
        let len = line.len();
        line.push('\n');
        if let Some(inner) = peer.upgrade() {
            inner.queued.fetch_sub(len, Ordering::AcqRel);
        }
        let wrote = writer.write_all(line.as_bytes()).await.is_ok() && writer.flush().await.is_ok();
        if !wrote {
            if let Some(inner) = peer.upgrade() {
                Peer(inner).close(HostError::Closed);
            }
            break;
        }
        if let Some(ack) = ack {
            let _ = ack.send(());
        }
    }
    let _ = writer.shutdown().await;
}

enum ReadLine {
    Line,
    Eof,
    TooLong,
}

/// Read one line into `buf` (without the newline), never buffering more than the cap.
async fn read_line<R>(reader: &mut R, buf: &mut Vec<u8>) -> std::io::Result<ReadLine>
where
    R: AsyncBufRead + Unpin,
{
    buf.clear();
    let n = (&mut *reader)
        .take(MAX_LINE_BYTES as u64 + 1)
        .read_until(b'\n', buf)
        .await?;
    if n == 0 {
        return Ok(ReadLine::Eof);
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
    } else if buf.len() > MAX_LINE_BYTES {
        return Ok(ReadLine::TooLong);
    }
    Ok(ReadLine::Line)
}

/// Removes a pending call's id when its future ends or is cancelled.
struct PendingGuard {
    peer: Peer,
    id: RequestId,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.peer.state().pending.remove(&self.id);
    }
}

#[cfg(test)]
#[path = "peer_tests.rs"]
mod tests;
