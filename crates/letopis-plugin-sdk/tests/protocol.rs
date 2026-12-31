//! Every method's JSON line, with the documented field names.
#![allow(clippy::expect_used)]

use std::collections::BTreeMap;

use letopis_plugin_sdk::protocol::*;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Map, json};

fn round<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(v: T, expect: &str) {
    let line = serde_json::to_string(&v).expect("serialise");
    assert_eq!(line, expect);
    assert_eq!(serde_json::from_str::<T>(&line).expect("parse"), v);
}

fn ts() -> jiff::Timestamp {
    "2026-12-19T10:00:00Z".parse().expect("timestamp")
}

#[test]
fn every_method_round_trips_with_documented_names() {
    round(
        InitializeParams {
            protocol: 1,
            plugin: "echo".into(),
            config: Map::new(),
            secrets: BTreeMap::from([("echo_token".into(), "t".into())]),
            data_dir: "/data/echo".into(),
            time_zone: "Europe/Sofia".into(),
            now: ts(),
        },
        r#"{"protocol":1,"plugin":"echo","config":{},"secrets":{"echo_token":"t"},"data_dir":"/data/echo","time_zone":"Europe/Sofia","now":"2026-12-19T10:00:00Z"}"#,
    );
    round(
        InitializeResult {
            name: "echo".into(),
            version: "0.1.0".into(),
        },
        r#"{"name":"echo","version":"0.1.0"}"#,
    );
    round(
        JobRunParams {
            job: "capture".into(),
            now: ts(),
        },
        r#"{"job":"capture","now":"2026-12-19T10:00:00Z"}"#,
    );
    round(
        JobRunResult {
            summary: "ran capture".into(),
        },
        r#"{"summary":"ran capture"}"#,
    );
    let args = json!({"text": "hi"}).as_object().cloned().expect("object");
    round(
        ToolCallParams {
            tool: "say".into(),
            args,
        },
        r#"{"tool":"say","args":{"text":"hi"}}"#,
    );
    round(ToolCallResult { text: "hi".into() }, r#"{"text":"hi"}"#);
    round(
        CommandRunParams {
            command: "hello".into(),
            args: vec!["a".into()],
        },
        r#"{"command":"hello","args":["a"]}"#,
    );
    round(
        CommandRunResult {
            output: "ok".into(),
        },
        r#"{"output":"ok"}"#,
    );
    round(
        CaptureAddParams {
            key: "k".into(),
            text: "t".into(),
            said_at: Some(ts()),
        },
        r#"{"key":"k","text":"t","said_at":"2026-12-19T10:00:00Z"}"#,
    );
    round(
        CaptureAddParams {
            key: "k".into(),
            text: "t".into(),
            said_at: None,
        },
        r#"{"key":"k","text":"t"}"#,
    );
    round(
        CaptureAddResult {
            capture: "c1".into(),
            duplicate: false,
        },
        r#"{"capture":"c1","duplicate":false}"#,
    );
    round(NotifyParams { text: "n".into() }, r#"{"text":"n"}"#);
    round(
        LogParams {
            level: LogLevel::Warn,
            message: "m".into(),
        },
        r#"{"level":"warn","message":"m"}"#,
    );
    round(Empty {}, "{}");
}

#[test]
fn the_envelope_has_one_line_shapes() {
    round(
        Request::new(1, METHOD_JOB_RUN, json!({"job": "x"})),
        r#"{"jsonrpc":"2.0","id":1,"method":"job.run","params":{"job":"x"}}"#,
    );
    round(
        Request::notification(METHOD_LOG, json!({})),
        r#"{"jsonrpc":"2.0","method":"log","params":{}}"#,
    );
    round(
        Response::ok(1, json!({})),
        r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
    );
    round(
        Response::err(2, CODE_UNKNOWN_METHOD, "no"),
        r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32601,"message":"no"}}"#,
    );
}
