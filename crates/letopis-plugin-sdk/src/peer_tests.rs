//! Unit tests for the outgoing queue limit.

use super::*;

#[tokio::test]
async fn a_full_outgoing_queue_closes_the_connection() {
    // Nobody reads the other end and the pipe is tiny, so the writer stalls.
    let (a, _b) = tokio::io::duplex(16);
    let (peer, _task) = Peer::start_with_limit(a, 1000);
    let big = serde_json::json!({"x": "y".repeat(2000)});
    let err = peer.notify("log", big).unwrap_err();
    assert_eq!(err, HostError::Protocol("outgoing queue full".into()));
    assert_eq!(
        peer.notify("log", Value::Null).unwrap_err(),
        HostError::Closed
    );
}

#[tokio::test]
async fn a_cancelled_call_removes_its_pending_id() {
    let (a, _b) = tokio::io::duplex(1024);
    let (peer, _task) = Peer::start(a);
    let call = peer.call("x", Value::Null, None);
    let _ = tokio::time::timeout(std::time::Duration::from_millis(20), call).await;
    assert!(peer.state().pending.is_empty());
}
