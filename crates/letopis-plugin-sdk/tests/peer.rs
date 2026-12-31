//! Both ends of the pipe over in-memory duplex streams.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(clippy::type_complexity)]
mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use common::{Recorder, init_params};
use jiff::Timestamp;
use letopis_plugin_sdk::protocol::{
    CODE_FAILURE, CODE_UNKNOWN_METHOD, InitializeParams, LogLevel, MAX_LINE_BYTES,
};
use letopis_plugin_sdk::{
    Connection, HostError, HostHandle, Info, Plugin, PluginError, ServeError, serve,
};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, duplex};

const T: Duration = Duration::from_secs(5);

#[derive(Default)]
struct TestPlugin {
    seen: Arc<Mutex<Option<InitializeParams>>>,
    host: Option<HostHandle>,
}

#[async_trait]
impl Plugin for TestPlugin {
    async fn initialize(
        &mut self,
        init: InitializeParams,
        host: HostHandle,
    ) -> Result<Info, PluginError> {
        host.log(LogLevel::Info, "hi");
        *self.seen.lock().unwrap() = Some(init);
        self.host = Some(host);
        Ok(Info {
            name: "test".into(),
            version: "9.9".into(),
        })
    }

    async fn run_job(&self, job: &str, now: Timestamp) -> Result<String, PluginError> {
        let host = self.host.as_ref().unwrap();
        let r = host.capture(job, "from the job", Some(now)).await?;
        Ok(format!("captured {}", r.capture))
    }

    async fn call_tool(&self, tool: &str, args: Map<String, Value>) -> Result<String, PluginError> {
        Ok(format!("{tool}:{}", Value::Object(args)))
    }
}

/// A connection to a served `TestPlugin`.
fn pair() -> (
    Connection,
    Arc<Recorder>,
    Arc<Mutex<Option<InitializeParams>>>,
    tokio::task::JoinHandle<Result<(), ServeError>>,
) {
    let (host_end, plugin_end) = duplex(4 * 1024 * 1024);
    let (host_r, host_w) = tokio::io::split(host_end);
    let (plugin_r, plugin_w) = tokio::io::split(plugin_end);
    let plugin = TestPlugin::default();
    let seen = plugin.seen.clone();
    let task = tokio::spawn(serve(plugin, plugin_r, plugin_w));
    let rec = Arc::new(Recorder::default());
    let conn = Connection::new(host_r, host_w, rec.clone());
    (conn, rec, seen, task)
}

#[tokio::test]
async fn initialize_passes_config_and_returns_the_name() {
    let (conn, rec, seen, _task) = pair();
    let info = conn.initialize(init_params(), T).await.unwrap();
    assert_eq!((info.name.as_str(), info.version.as_str()), ("test", "9.9"));
    let got = seen.lock().unwrap().clone().unwrap();
    assert_eq!(got.config["mode"], "fast");
    assert_eq!(got.secrets["echo_token"], "s3");
    assert_eq!(got.data_dir, "/tmp/test-data");
    // the plugin's log notification reaches the host
    tokio::time::timeout(T, async {
        while rec.logs.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_tool_call_round_trips() {
    let (conn, _rec, _seen, _task) = pair();
    conn.initialize(init_params(), T).await.unwrap();
    let args = json!({"text": "x"}).as_object().unwrap().clone();
    let out = conn.call_tool("say", args, T).await.unwrap();
    assert_eq!(out, "say:{\"text\":\"x\"}");
}

#[tokio::test]
async fn a_capture_during_a_job_reaches_the_host_before_the_reply() {
    let (conn, rec, _seen, _task) = pair();
    conn.initialize(init_params(), T).await.unwrap();
    let now: Timestamp = "2026-12-19T11:00:00Z".parse().unwrap();
    let summary = conn.run_job("capture", now, T).await.unwrap();
    assert_eq!(summary, "captured cap-1");
    let caps = rec.captures.lock().unwrap();
    assert_eq!(caps.len(), 1);
    assert_eq!(caps[0].key, "capture");
    assert_eq!(caps[0].said_at, Some(now));
}

#[tokio::test]
async fn a_request_before_initialize_is_refused() {
    let (conn, _rec, _seen, _task) = pair();
    let err = conn
        .request("tool.call", json!({"tool": "say", "args": {}}), T)
        .await
        .unwrap_err();
    assert_eq!(
        err,
        HostError::Remote {
            code: CODE_FAILURE,
            message: "not initialized".into()
        }
    );
}

#[tokio::test]
async fn unknown_method_and_missing_params_have_their_codes() {
    let (conn, _rec, _seen, _task) = pair();
    conn.initialize(init_params(), T).await.unwrap();
    match conn.request("nope", json!({}), T).await.unwrap_err() {
        HostError::Remote { code, .. } => assert_eq!(code, CODE_UNKNOWN_METHOD),
        other => panic!("{other:?}"),
    }
    match conn.request("job.run", Value::Null, T).await.unwrap_err() {
        HostError::Remote { code, .. } => assert_eq!(code, -32602),
        other => panic!("{other:?}"),
    }
    // shutdown is fine without params
    conn.request("shutdown", Value::Null, T).await.unwrap();
}

#[tokio::test]
async fn shutdown_answers_then_serve_returns_ok() {
    let (conn, _rec, _seen, task) = pair();
    conn.initialize(init_params(), T).await.unwrap();
    conn.shutdown(T).await.unwrap();
    assert!(task.await.unwrap().is_ok());
}

#[tokio::test]
async fn a_plugin_that_never_answers_times_out() {
    let (host_end, _silent) = duplex(1024 * 1024);
    let (r, w) = tokio::io::split(host_end);
    let conn = Connection::new(r, w, Arc::new(Recorder::default()));
    let err = conn
        .call_tool("say", Map::new(), Duration::from_millis(50))
        .await
        .unwrap_err();
    assert_eq!(err, HostError::Timeout);
}

#[tokio::test]
async fn a_closed_pipe_is_closed() {
    let (host_end, other) = duplex(1024);
    let (r, w) = tokio::io::split(host_end);
    let conn = Connection::new(r, w, Arc::new(Recorder::default()));
    drop(other);
    let err = conn.shutdown(T).await.unwrap_err();
    assert_eq!(err, HostError::Closed);
    assert_eq!(conn.shutdown(T).await.unwrap_err(), HostError::Closed);
}

#[tokio::test]
async fn a_two_mib_line_is_a_protocol_error_and_closes_the_host_side() {
    let (host_end, other) = duplex(4 * 1024 * 1024);
    let (r, w) = tokio::io::split(host_end);
    let conn = Connection::new(r, w, Arc::new(Recorder::default()));
    let (mut other_r, mut other_w) = tokio::io::split(other);
    let writer = tokio::spawn(async move {
        let mut line = vec![b'a'; 2 * MAX_LINE_BYTES];
        line.push(b'\n');
        let _ = other_w.write_all(&line).await;
        other_w
    });
    let err = conn.call_tool("say", Map::new(), T).await.unwrap_err();
    assert!(matches!(err, HostError::Protocol(_)), "{err:?}");
    assert_eq!(conn.shutdown(T).await.unwrap_err(), HostError::Closed);
    // the host closed its writer: the other end reads to EOF
    let mut sink = Vec::new();
    tokio::time::timeout(T, other_r.read_to_end(&mut sink))
        .await
        .unwrap()
        .unwrap();
    let _ = writer.await;
}

#[tokio::test]
async fn a_two_mib_line_ends_serve_with_a_protocol_error() {
    let (host_end, plugin_end) = duplex(4 * 1024 * 1024);
    let (plugin_r, plugin_w) = tokio::io::split(plugin_end);
    let task = tokio::spawn(serve(TestPlugin::default(), plugin_r, plugin_w));
    let (mut host_r, mut host_w) = tokio::io::split(host_end);
    let writer = tokio::spawn(async move {
        let mut line = vec![b'a'; 2 * MAX_LINE_BYTES];
        line.push(b'\n');
        let _ = host_w.write_all(&line).await;
        host_w
    });
    let res = tokio::time::timeout(T, task).await.unwrap().unwrap();
    assert!(matches!(res, Err(ServeError::Protocol(_))));
    let mut sink = Vec::new();
    tokio::time::timeout(T, host_r.read_to_end(&mut sink))
        .await
        .unwrap()
        .unwrap();
    let _ = writer.await;
}

struct Blocker {
    gate: Arc<tokio::sync::Semaphore>,
    now: Arc<std::sync::atomic::AtomicUsize>,
    max: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait]
impl Plugin for Blocker {
    async fn initialize(
        &mut self,
        _: InitializeParams,
        _: HostHandle,
    ) -> Result<Info, PluginError> {
        Ok(Info {
            name: "b".into(),
            version: "1".into(),
        })
    }

    async fn call_tool(&self, _: &str, _: Map<String, Value>) -> Result<String, PluginError> {
        use std::sync::atomic::Ordering::SeqCst;
        let n = self.now.fetch_add(1, SeqCst) + 1;
        self.max.fetch_max(n, SeqCst);
        let _ = self.gate.acquire().await.unwrap();
        self.now.fetch_sub(1, SeqCst);
        Ok("done".into())
    }
}

#[tokio::test]
async fn a_flood_of_requests_is_capped_and_the_extras_get_a_busy_error() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let (max, now) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (host_end, plugin_end) = duplex(4 * 1024 * 1024);
    let (pr, pw) = tokio::io::split(plugin_end);
    tokio::spawn(serve(
        Blocker {
            gate: gate.clone(),
            now: now.clone(),
            max: max.clone(),
        },
        pr,
        pw,
    ));
    let (hr, hw) = tokio::io::split(host_end);
    let conn = Connection::new(hr, hw, Arc::new(Recorder::default()));
    conn.initialize(init_params(), T).await.unwrap();

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    for _ in 0..10_000 {
        let (conn, tx) = (conn.clone(), tx.clone());
        tokio::spawn(async move {
            let _ = tx.send(conn.call_tool("block", Map::new(), T).await);
        });
    }
    let mut busy = 0;
    while busy < 10_000 - 64 {
        match tokio::time::timeout(T, rx.recv()).await.unwrap().unwrap() {
            Err(HostError::Remote { code, message }) => {
                assert_eq!(code, CODE_FAILURE);
                assert_eq!(message, "too many requests in flight");
                busy += 1;
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(max.load(SeqCst), 64);
    gate.add_permits(10_000);
    for _ in 0..64 {
        assert_eq!(rx.recv().await.unwrap().unwrap(), "done");
    }
    // the connection still works afterwards
    assert_eq!(
        conn.call_tool("block", Map::new(), T).await.unwrap(),
        "done"
    );
}

#[tokio::test]
async fn debug_output_never_shows_a_secret_value() {
    let p = init_params();
    let text = format!("{p:?}");
    assert!(
        text.contains("echo_token") && !text.contains("s3"),
        "{text}"
    );
    let req = letopis_plugin_sdk::protocol::Request::new(
        1,
        "initialize",
        serde_json::to_value(&p).unwrap(),
    );
    assert!(!format!("{req:?}").contains("s3"));
    // a bad initialize does not quote the value back
    let (conn, _rec, _seen, _task) = pair();
    let mut bad = serde_json::to_value(&p).unwrap();
    bad["protocol"] = json!("s3-secret-value");
    let err = conn.request("initialize", bad, T).await.unwrap_err();
    assert!(!format!("{err:?}").contains("s3-secret-value"), "{err:?}");
}

#[tokio::test]
async fn a_second_initialize_is_refused() {
    let (conn, _rec, _seen, _task) = pair();
    conn.initialize(init_params(), T).await.unwrap();
    assert_eq!(
        conn.initialize(init_params(), T).await.unwrap_err(),
        HostError::Remote {
            code: CODE_FAILURE,
            message: "already initialized".into()
        }
    );
}

#[tokio::test]
async fn closing_the_connection_fails_pending_calls() {
    let (host_end, _silent) = duplex(1024 * 1024);
    let (r, w) = tokio::io::split(host_end);
    let conn = Connection::new(r, w, Arc::new(Recorder::default()));
    let c2 = conn.clone();
    let call = tokio::spawn(async move { c2.shutdown(T).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    conn.close();
    assert_eq!(call.await.unwrap().unwrap_err(), HostError::Closed);
}

#[tokio::test]
async fn a_malformed_request_with_an_id_gets_an_invalid_request_reply() {
    let (host_end, plugin_end) = duplex(1024 * 1024);
    let (pr, pw) = tokio::io::split(plugin_end);
    tokio::spawn(serve(TestPlugin::default(), pr, pw));
    let (hr, mut hw) = tokio::io::split(host_end);
    hw.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":5}\n")
        .await
        .unwrap();
    let mut line = String::new();
    tokio::io::BufReader::new(hr)
        .read_line(&mut line)
        .await
        .unwrap();
    let v: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(v["id"], 7);
    assert_eq!(v["error"]["code"], -32600);
}
