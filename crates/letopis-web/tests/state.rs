//! The shared state's tests (moved from `src/state.rs`): what
//! [`WebState`] keeps when the chat helper is wired over it.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use std::sync::Arc;

use letopis_web::chat::AppInbound;
use support::{Noop, app};

/// `with_chat` keeps the start mark: the mark made
/// in `new` stands after the chat helper is wired.
#[tokio::test]
async fn with_chat_keeps_the_mark() {
    let app = app().await;
    let before = app.state.clone();
    let mark = before
        .start_mark()
        .expect("the state made a mark")
        .to_string();
    let inbound = Arc::new(AppInbound::new(
        app.store.clone(),
        Arc::new(Noop),
        app.clock.clone(),
    ));
    let after = before.with_chat(inbound);
    assert_eq!(after.start_mark(), Some(mark.as_str()));
    assert!(after.chat().is_some(), "the helper stands");
}
