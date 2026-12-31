//! The small same-file fixes' tests, split out of
//! `tests.rs` so every file of the module stays under the line rule.

use std::collections::BTreeSet;
use std::sync::Arc;

use super::tests::seeded;
use super::*;
use letopis_core::admin::PluginApprovalState;
use letopis_testkit::FakeClock;

/// A refused scope call changes nothing: the real
/// `change_scopes` computes the new set on a copy and writes only when it
/// stands — an empty result refuses before any write.
#[tokio::test]
async fn a_refused_scope_call_changes_nothing() {
    let (admin, clock) = seeded();
    let state = Stateful::new(admin, clock).await;
    let clients = state.clients().await.unwrap();
    let held: BTreeSet<Scope> = clients[0].scopes.iter().cloned().collect();
    let remove: Vec<Scope> = held.iter().cloned().collect();
    let refused = state
        .change_client_scopes("hermes", &[], &remove)
        .await
        .unwrap();
    assert!(
        matches!(refused, AdminReply::Refused(_)),
        "the empty result refuses: {refused:?}"
    );
    let clients = state.clients().await.unwrap();
    assert_eq!(clients[0].scopes, held, "the refused call changed nothing");
}

/// The revocation keeps the last call: the real revoke writes
/// the revocation only, and the list reads the latest call from the calls.
#[tokio::test]
async fn revoke_keeps_the_last_call() {
    let (admin, clock) = seeded();
    let state = Stateful::new(admin, clock).await;
    let revoked = state.revoke_client("hermes").await.unwrap();
    assert!(
        matches!(revoked, AdminReply::Done(_)),
        "the revocation went through: {revoked:?}"
    );
    let clients = state.clients().await.unwrap();
    assert!(clients[0].revoked_at.is_some(), "the revocation stands");
    assert!(
        clients[0].last_call.is_some(),
        "the last call stands through the revocation"
    );
}

/// An approval never previewed refuses: no digest matches a
/// plugin the review page never showed, the real approve comparing against the
/// plugin's files, never against "no review yet".
#[tokio::test]
async fn an_approval_never_previewed_refuses() {
    let (admin, clock) = seeded();
    let state = Stateful::new(admin, clock).await;
    let fresh = state.plugin_approve("notes", "d1").await.unwrap();
    assert!(
        matches!(fresh, AdminReply::Refused(_)),
        "the never-previewed digest refuses: {fresh:?}"
    );
    let plugins = state.plugins().await.unwrap();
    assert_ne!(
        plugins[0].approval,
        PluginApprovalState::Approved,
        "the refusal approves nothing"
    );
}

/// The first collector save on an empty server creates its section: the real `set` writes a section that was not stored yet, as a
/// saved one.
#[tokio::test]
async fn the_first_save_creates_a_missing_section() {
    let admin = Arc::new(FakeAdmin::default());
    let clock = Arc::new(FakeClock::new());
    let state = Stateful::new(admin, clock).await;
    let reply = state
        .set_setting("collector.tabletop", "{ firefox = { enabled = true } }")
        .await
        .unwrap();
    assert!(
        matches!(reply, AdminReply::Done(_)),
        "the write went through: {reply:?}"
    );
    let sections = state.sections().await.unwrap();
    let collector = sections
        .iter()
        .find(|entry| entry.name == "collector")
        .unwrap();
    let enabled = collector
        .keys
        .iter()
        .find(|key| key.path == "collector.tabletop.firefox.enabled")
        .unwrap();
    assert_eq!(enabled.value, "true", "the key stands in the new section");
}

/// A Changed line stands only when the value differs: the
/// restore and the collector's spread read the real diff, which shows no line
/// for equal leaves.
#[tokio::test]
async fn changed_lines_stand_only_when_the_value_differs() {
    let (admin, clock) = seeded();
    let state = Stateful::new(admin, clock).await;
    let done = state.set_setting("budget.monthly_usd", "3").await.unwrap();
    let AdminReply::Done(done) = done else {
        panic!("the write went through");
    };
    let change = done.change.expect("the change row").to_string();
    let undo = state.undo_setting(&change).await.unwrap();
    assert!(
        matches!(undo, AdminReply::Done(_)),
        "the undo went through: {undo:?}"
    );
    let history = state.settings_history(10).await.unwrap();
    let undo_row = history[0].id.clone();
    let diffs = state.settings_diffs(u32::MAX).await.unwrap();
    let undo_diff = diffs
        .iter()
        .find(|diff| diff.id == undo_row)
        .expect("the undo row's diff");
    assert!(
        undo_diff.lines.is_empty(),
        "the same value's undo shows no line: {:?}",
        undo_diff.lines
    );
    let spread = state
        .set_setting("collector.laptop", "{ firefox = { enabled = true } }")
        .await
        .unwrap();
    let AdminReply::Done(spread) = spread else {
        panic!("the write went through");
    };
    let change = spread.change.expect("the change row").to_string();
    let diffs = state.settings_diffs(u32::MAX).await.unwrap();
    let spread_diff = diffs
        .iter()
        .find(|diff| diff.id == change)
        .expect("the spread's diff");
    assert!(
        spread_diff.lines.is_empty(),
        "the equal collector member shows no line: {:?}",
        spread_diff.lines
    );
}
