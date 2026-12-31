//! The home list and `send_home`: the first home that takes the message wins.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::RecordingChat;
use letopis_core::chat::{ChannelRef, Outbound};
use letopis_engine::home::send_home;

fn refs(names: &[&str]) -> Vec<ChannelRef> {
    names.iter().map(|n| ChannelRef((*n).to_string())).collect()
}

/// 1. The first home failing sends to the second.
#[tokio::test]
async fn a_failing_first_home_falls_through_to_the_second() {
    let chat = RecordingChat::default();
    chat.fail_channel("a:owner");
    let target = send_home(&chat, &refs(&["a:owner", "b:owner"]), |home| {
        Outbound::text(home.clone(), "hello")
    })
    .await
    .unwrap();
    assert_eq!(target.channel.0, "b:owner");
    assert_eq!(chat.sent().len(), 1);
    assert_eq!(chat.sent()[0].channel.0, "b:owner");
}

/// 2. Every home failing is an error: the last one's.
#[tokio::test]
async fn every_home_failing_is_an_error() {
    let chat = RecordingChat::default();
    chat.fail_channel("a:owner");
    chat.fail_channel("b:owner");
    let err = send_home(&chat, &refs(&["a:owner", "b:owner"]), |home| {
        Outbound::text(home.clone(), "hello")
    })
    .await
    .unwrap_err();
    assert!(err.to_string().contains("b:owner"), "{err}");
    assert!(chat.sent().is_empty());
}

/// 3. A working first home is the only one used: never both.
#[tokio::test]
async fn a_working_first_home_is_the_only_one_used() {
    let chat = RecordingChat::default();
    send_home(&chat, &refs(&["a:owner", "b:owner"]), |home| {
        Outbound::text(home.clone(), "hello")
    })
    .await
    .unwrap();
    let sent = chat.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].channel.0, "a:owner");
}

/// 4. An empty list is an error, not a silent success.
#[tokio::test]
async fn an_empty_list_sends_nothing() {
    let chat = RecordingChat::default();
    let result = send_home(&chat, &[], |home| Outbound::text(home.clone(), "hello")).await;
    assert!(result.is_err());
    assert!(chat.sent().is_empty());
}
