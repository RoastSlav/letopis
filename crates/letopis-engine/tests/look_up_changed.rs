//! The changed list of `look_up`: the window's rows are scanned
//! past the removed ones, the newest twenty are shown and the cut is said out loud, and
//! every line says whether the item was added in the window or only changed there. The
//! plain search keeps its eight and no mark.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use jiff::{SignedDuration, Timestamp};
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind};
use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::model::Role;
use letopis_core::ports::KnowledgeWrite;
use letopis_engine::answer::Bayun;
use letopis_testkit::fixtures::ts;
use serde_json::json;

/// The window the changed tests ask for: 2026-12-01 to 2026-12-07, Sofia.
const SINCE: &str = "2026-12-01";
const UNTIL: &str = "2026-12-07";
/// The minute every seeded change sits on, 2026-12-05 09:00 UTC.
const BASE: &str = "2026-12-05T09:00:00Z";

/// `n` minutes after the base minute.
fn minute(n: i64) -> Timestamp {
    ts(BASE)
        .checked_add(SignedDuration::from_secs(n * 60))
        .unwrap()
}

/// Seeds one item created at `created`, touched at `updated` when the two differ, so
/// `created_at` and `updated_at` can fall on different days. Returns its id.
async fn seed_at(tb: &Testbed, title: &str, created: Timestamp, updated: Timestamp) -> ItemId {
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Note, title),
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    let id = tb
        .store
        .apply(set, created)
        .await
        .unwrap()
        .created(0)
        .unwrap();
    if updated != created {
        touch(tb, id, updated).await;
    }
    id
}

/// Touches `id` at `at`: its `updated_at` moves, its `created_at` stays.
async fn touch(tb: &Testbed, id: ItemId, at: Timestamp) {
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id,
            patch: ItemPatch {
                body: Some("touched".to_string()),
                ..ItemPatch::default()
            },
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(set, at).await.unwrap();
}

/// Marks `id` removed at `at` (a mark, never a delete): the changed scan drops it.
async fn remove(tb: &Testbed, id: ItemId, at: Timestamp) {
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Remove {
            id,
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(set, at).await.unwrap();
}

/// One `look_up` call with `args`: the model calls it, the answer follows, and the test
/// gets the tool result's text and the level the second request went out at.
async fn run(tb: &Testbed, question: &str, args: serde_json::Value) -> (String, Sensitivity) {
    tb.models
        .answer_json(Role::Chat, json!({"tool": "look_up", "args": args}));
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    let id = tb.save_enriched_capture(question).await;
    Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();
    let requests = tb.models.requests_for(Role::Chat);
    let user = &requests[1].user;
    let marker = "TOOL RESULT (look_up): ";
    let at = user
        .rfind(marker)
        .expect("the request carries the tool result")
        + marker.len();
    (user[at..].to_string(), requests[1].sensitivity)
}

/// How many numbered item lines the result carries.
fn shown(result: &str) -> usize {
    result.lines().filter(|line| line.starts_with('[')).count()
}

/// Nine removed items newer than the only live one no longer hide it:
/// the scan reads past them, the removed ones are dropped, and the window is not reported
/// empty.
#[tokio::test]
async fn the_live_item_is_shown_when_newer_removed_ones_fill_the_scan() {
    let tb = Testbed::new();
    seed_at(
        &tb,
        "Telescope plan",
        ts("2026-12-02T10:00:00Z"),
        ts("2026-12-02T10:00:00Z"),
    )
    .await;
    for i in 0..9 {
        let dead = seed_at(
            &tb,
            &format!("Old note {i}"),
            ts("2026-12-06T10:00:00Z"),
            ts("2026-12-06T10:00:00Z"),
        )
        .await;
        remove(&tb, dead, minute(1440 + i)).await;
    }

    let (result, _) = run(
        &tb,
        "what changed this week?",
        json!({"changed": true, "since": SINCE, "until": UNTIL}),
    )
    .await;

    assert!(
        result.contains("Telescope plan"),
        "the live item is shown: {result}"
    );
    assert!(
        !result.contains("nothing in that window"),
        "the window is not empty, so no unfiltered rerun: {result}"
    );
}

/// Twenty-one changes in the window show twenty and say the rest are cut: the cut is said, never silent.
#[tokio::test]
async fn twenty_one_changes_show_twenty_and_say_the_rest() {
    let tb = Testbed::new();
    for i in 0..21 {
        seed_at(&tb, &format!("Note {i}"), ts(BASE), minute(i)).await;
    }

    let (result, _) = run(
        &tb,
        "what changed this week?",
        json!({"changed": true, "since": SINCE, "until": UNTIL}),
    )
    .await;

    assert_eq!(shown(&result), 20, "twenty are shown: {result}");
    assert!(
        result.contains(
            "(20 of 21 changed in this window; ask for a shorter window to see the others)"
        ),
        "the cut is said: {result}"
    );
}

/// Twenty changes show all twenty and no cut line: the line is for
/// what is left over, not for a full page.
#[tokio::test]
async fn twenty_changes_show_no_cut_line() {
    let tb = Testbed::new();
    for i in 0..20 {
        seed_at(&tb, &format!("Note {i}"), ts(BASE), minute(i)).await;
    }

    let (result, _) = run(
        &tb,
        "what changed this week?",
        json!({"changed": true, "since": SINCE, "until": UNTIL}),
    )
    .await;

    assert_eq!(shown(&result), 20, "all twenty are shown: {result}");
    assert!(
        !result.contains("ask for a shorter window"),
        "nothing is left over, so no cut line: {result}"
    );
}

/// More than two hundred changes: the scan is full, so the cut says "more than 200" — the count is of items, not of the rows the read held.
#[tokio::test]
async fn more_than_two_hundred_changes_say_more_than_two_hundred() {
    let tb = Testbed::new();
    for i in 0..201 {
        seed_at(&tb, &format!("Note {i}"), ts(BASE), minute(i)).await;
    }

    let (result, _) = run(
        &tb,
        "what changed this week?",
        json!({"changed": true, "since": SINCE, "until": UNTIL}),
    )
    .await;

    assert_eq!(shown(&result), 20, "twenty are shown: {result}");
    assert!(
        result.contains("(20 of more than 200 changed in this window; ask for a shorter window to see the others)"),
        "the full scan says more than 200: {result}"
    );
}

/// The mark at the window's edges: an item created at the window's
/// start is `added`, one created a second before it is `changed`, and one created inside
/// is `added` too.
#[tokio::test]
async fn the_mark_says_added_at_the_window_edges() {
    let tb = Testbed::new();
    // The window 2026-12-01..=2026-12-07 in Sofia starts 2026-11-30T22:00:00Z.
    seed_at(
        &tb,
        "At the start",
        ts("2026-11-30T22:00:00Z"),
        ts("2026-12-03T10:00:00Z"),
    )
    .await;
    seed_at(
        &tb,
        "A second before",
        ts("2026-11-30T21:59:59Z"),
        ts("2026-12-03T10:00:00Z"),
    )
    .await;
    seed_at(
        &tb,
        "Inside",
        ts("2026-12-03T10:00:00Z"),
        ts("2026-12-03T10:00:00Z"),
    )
    .await;

    let (result, _) = run(
        &tb,
        "what changed this week?",
        json!({"changed": true, "since": SINCE, "until": UNTIL}),
    )
    .await;

    assert!(
        result.contains("\"At the start\" (added,"),
        "the item created at the window's start is added: {result}"
    );
    assert!(
        result.contains("\"A second before\" (changed,"),
        "the one created a second before the window is only changed: {result}"
    );
    assert!(
        result.contains("\"Inside\" (added,"),
        "the one created inside is added: {result}"
    );
}

/// The plain search keeps its eight and no mark: the added/changed
/// mark belongs to the changed list alone.
#[tokio::test]
async fn the_plain_search_keeps_eight_and_has_no_mark() {
    let tb = Testbed::new();
    for i in 0..10 {
        seed_at(&tb, &format!("Telescope plan {i}"), ts(BASE), ts(BASE)).await;
    }

    let (result, _) = run(
        &tb,
        "what do I know about telescopes?",
        json!({"query": "telescope"}),
    )
    .await;

    assert_eq!(
        shown(&result),
        8,
        "the plain search keeps its eight: {result}"
    );
    assert!(
        !result.contains("(added,") && !result.contains("(changed,"),
        "no mark on a plain line: {result}"
    );
}

/// A sensitive item outside the twenty does not raise the request's level: the cut keeps it out, and only the shown items raise the level, as today.
#[tokio::test]
async fn a_sensitive_item_outside_the_twenty_does_not_raise_the_level() {
    let tb = Testbed::new();
    for i in 0..20 {
        seed_at(&tb, &format!("Note {i}"), ts(BASE), minute(i)).await;
    }
    // The twenty-first, the oldest: sensitive, and outside the twenty shown.
    let mut draft = ItemDraft::new(ItemKind::Note, "Confidential diary");
    draft.sensitivity = Sensitivity::Sensitive;
    tb.store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![ChangeOp::Create {
                    draft,
                    reason: "test fixture".to_string(),
                }],
                role: None,
                model: None,
            },
            ts("2026-12-01T09:00:00Z"),
        )
        .await
        .unwrap();

    let (_, sensitivity) = run(
        &tb,
        "what changed this week?",
        json!({"changed": true, "since": SINCE, "until": UNTIL}),
    )
    .await;

    assert_eq!(
        sensitivity,
        Sensitivity::Normal,
        "the cut keeps the sensitive item out of the request"
    );
}

/// The tool's own description carries what the changed list does:
/// the added/changed mark and the cut, so the model knows to tell the user.
#[test]
fn the_description_says_the_mark_and_the_cut() {
    let described = letopis_engine::tools::Tools::standard().describe_all();
    assert!(
        described.contains("a changed-mode line says `added` or `changed`"),
        "the mark is described: {described}"
    );
    assert!(
        described.contains("tell the owner"),
        "the cut is described: {described}"
    );
}

/// Two hundred and one removed items newer than the only live one do not fill the read
/// and hide it: the removed ones are left out by the query itself,
/// before the limit, so the live one is shown and the window is not called empty.
#[tokio::test]
async fn two_hundred_and_one_removed_items_do_not_hide_the_live_one() {
    let tb = Testbed::new();
    seed_at(
        &tb,
        "Telescope plan",
        ts("2026-12-02T10:00:00Z"),
        ts("2026-12-02T10:00:00Z"),
    )
    .await;
    for i in 0..201 {
        let dead = seed_at(
            &tb,
            &format!("Old note {i}"),
            ts("2026-12-06T10:00:00Z"),
            ts("2026-12-06T10:00:00Z"),
        )
        .await;
        remove(&tb, dead, minute(1440 + i)).await;
    }

    let (result, _) = run(
        &tb,
        "what changed this week?",
        json!({"changed": true, "since": SINCE, "until": UNTIL}),
    )
    .await;

    assert!(
        result.contains("Telescope plan"),
        "the live item is shown: {result}"
    );
    assert!(
        !result.contains("nothing in that window"),
        "the window is not empty, so no unfiltered rerun: {result}"
    );
}

/// The fallback is not filled by removed items either: an empty
/// window reruns unfiltered with the removed ones left out, so the live item comes.
#[tokio::test]
async fn the_fallback_is_not_filled_by_removed_items() {
    let tb = Testbed::new();
    seed_at(
        &tb,
        "Telescope plan",
        ts("2026-12-01T10:00:00Z"),
        ts("2026-12-01T10:00:00Z"),
    )
    .await;
    for i in 0..20 {
        let dead = seed_at(
            &tb,
            &format!("Old note {i}"),
            ts("2026-12-05T10:00:00Z"),
            ts("2026-12-05T10:00:00Z"),
        )
        .await;
        remove(&tb, dead, minute(1440 + i)).await;
    }

    let (result, _) = run(
        &tb,
        "what changed then?",
        json!({"changed": true, "since": "2025-01-01", "until": "2025-01-05"}),
    )
    .await;

    assert!(
        result.contains("Telescope plan"),
        "the fallback carries the live item: {result}"
    );
    assert!(
        !result.contains("nothing stored matches"),
        "the fallback is not empty: {result}"
    );
}

/// Exactly two hundred changes say the exact count: the read holds
/// one more than the largest count it names, so a full two hundred is not "more than".
#[tokio::test]
async fn exactly_two_hundred_changes_say_the_exact_count() {
    let tb = Testbed::new();
    for i in 0..200 {
        seed_at(&tb, &format!("Note {i}"), ts(BASE), minute(i)).await;
    }

    let (result, _) = run(
        &tb,
        "what changed this week?",
        json!({"changed": true, "since": SINCE, "until": UNTIL}),
    )
    .await;

    assert_eq!(shown(&result), 20, "twenty are shown: {result}");
    assert!(
        result.contains(
            "(20 of 200 changed in this window; ask for a shorter window to see the others)"
        ),
        "the count is exact: {result}"
    );
}

/// A fallback of twenty-one says its own line: the items are stored,
/// not changed in this window, so the cut says so.
#[tokio::test]
async fn a_fallback_of_twenty_one_says_its_own_line() {
    let tb = Testbed::new();
    for i in 0..21 {
        seed_at(&tb, &format!("Note {i}"), ts(BASE), minute(i)).await;
    }

    let (result, _) = run(
        &tb,
        "what changed then?",
        json!({"changed": true, "since": "2025-01-01", "until": "2025-01-05"}),
    )
    .await;

    assert_eq!(shown(&result), 20, "twenty are shown: {result}");
    assert!(
        result.contains("nothing in that window; unfiltered results:"),
        "the empty window is said: {result}"
    );
    assert!(
        result.contains("(20 of 21 stored items; ask for a window to see others)"),
        "the fallback's own cut line: {result}"
    );
}

/// The end edge of the mark: seen through the fallback, an item
/// created after `until` says `changed`, and one created exactly at `until` too — the
/// bound is exclusive, so neither lies in the window.
#[tokio::test]
async fn the_end_edge_of_the_mark_is_exclusive() {
    let tb = Testbed::new();
    // The window 2026-12-01..=2026-12-07 in Sofia ends 2026-12-07T22:00:00Z, exclusive.
    seed_at(
        &tb,
        "After the window",
        ts("2026-12-08T10:00:00Z"),
        ts("2026-12-08T10:00:00Z"),
    )
    .await;
    seed_at(
        &tb,
        "At the end",
        ts("2026-12-07T22:00:00Z"),
        ts("2026-12-07T22:00:00Z"),
    )
    .await;

    let (result, _) = run(
        &tb,
        "what changed then?",
        json!({"changed": true, "since": SINCE, "until": UNTIL}),
    )
    .await;

    assert!(
        result.contains("\"After the window\" (changed,"),
        "one created after the window is only changed: {result}"
    );
    assert!(
        result.contains("\"At the end\" (changed,"),
        "one created exactly at the end is only changed too: {result}"
    );
}

/// A window with only `since`: what was created after it is
/// `added`, what was created before it is `changed`.
#[tokio::test]
async fn a_lone_since_marks_what_was_created_after_it() {
    let tb = Testbed::new();
    seed_at(
        &tb,
        "Before the start",
        ts("2026-11-29T10:00:00Z"),
        ts("2026-12-05T10:00:00Z"),
    )
    .await;
    seed_at(
        &tb,
        "After the start",
        ts("2026-12-03T10:00:00Z"),
        ts("2026-12-05T10:00:00Z"),
    )
    .await;

    let (result, _) = run(
        &tb,
        "what changed?",
        json!({"changed": true, "since": SINCE}),
    )
    .await;

    assert!(
        result.contains("\"Before the start\" (changed,"),
        "one created before the window is only changed: {result}"
    );
    assert!(
        result.contains("\"After the start\" (added,"),
        "one created after it is added: {result}"
    );
}

/// A window with only `until`: what was created before it is
/// `added`; one created after it, seen through the fallback because the window holds
/// nothing else, is `changed`.
#[tokio::test]
async fn a_lone_until_marks_what_was_created_before_it() {
    let tb = Testbed::new();
    // Created before `until` and updated after it: the window holds nothing, so the
    // fallback carries it.
    seed_at(
        &tb,
        "Before the end",
        ts("2026-12-03T10:00:00Z"),
        ts("2026-12-08T10:00:00Z"),
    )
    .await;
    seed_at(
        &tb,
        "After the end",
        ts("2026-12-09T10:00:00Z"),
        ts("2026-12-09T10:00:00Z"),
    )
    .await;

    let (result, _) = run(
        &tb,
        "what changed?",
        json!({"changed": true, "until": UNTIL}),
    )
    .await;

    assert!(
        result.contains("\"Before the end\" (added,"),
        "one created before the window is added: {result}"
    );
    assert!(
        result.contains("\"After the end\" (changed,"),
        "one created after it is only changed: {result}"
    );
}

/// No window at all: nothing lies "in" one, so every line says
/// `changed`.
#[tokio::test]
async fn no_window_marks_everything_changed() {
    let tb = Testbed::new();
    seed_at(
        &tb,
        "Old note",
        ts("2026-12-01T10:00:00Z"),
        ts("2026-12-05T10:00:00Z"),
    )
    .await;

    let (result, _) = run(&tb, "what changed?", json!({"changed": true})).await;

    assert!(
        result.contains("\"Old note\" (changed,"),
        "the line says changed: {result}"
    );
    assert!(
        !result.contains("(added,"),
        "nothing is added without a window: {result}"
    );
}
