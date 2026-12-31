//! The `look_up` tests: the numbered lines, the price, the closed window
//! (`closed: true`) and the vector search.

use super::{ctx, seed, seed_closed};
use crate::tools::{LookUp, Tool};
use async_trait::async_trait;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, RunKind};
use letopis_core::error::{FetchError, ModelError};
use letopis_core::item::{ItemKind, ItemStatus, Sensitivity};
use letopis_core::ports::{Clock, Embedder};
use letopis_testkit::FakeClock;
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn look_up_finds_items_as_numbered_lines() {
    let c = ctx(Err(FetchError::NotFound));
    seed(
        &c.deps.store,
        ItemKind::Task,
        "Fix the bike chain",
        "the chain slips on the big ring",
        Sensitivity::Normal,
    )
    .await;

    let out = LookUp.call(&json!({"query": "bike"}), &c).await.unwrap();

    assert!(out.contains("[1] task \"Fix the bike chain\""), "{out}");
    assert!(out.contains("the chain slips on the big ring"), "{out}");
}

/// An item found through `look_up` shows its price — every item line
/// carries it, however the item was found.
#[tokio::test]
async fn look_up_shows_the_price_of_a_priced_item() {
    let c = ctx(Err(FetchError::NotFound));
    let mut draft = ItemDraft::new(ItemKind::Intention, "SOLACE presence sensor");
    draft.price = Some("21 €".to_string());
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft,
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    c.deps
        .store
        .apply(set, FakeClock::new().now())
        .await
        .unwrap()
        .created(0)
        .expect("a create makes an item");

    let out = LookUp.call(&json!({"query": "SOLACE"}), &c).await.unwrap();

    assert!(
        out.contains("price: 21 €"),
        "the look_up line carries the price: {out}"
    );
}

/// `look_up` with `"closed": true` finds the dropped item, its line marked
/// `[dropped]` — the model says the status when it matters.
#[tokio::test]
async fn look_up_with_closed_finds_dropped_items_marked() {
    let c = ctx(Err(FetchError::NotFound));
    seed_closed(
        &c.deps.store,
        ItemKind::Task,
        "Fix the bike chain",
        ItemStatus::Dropped,
    )
    .await;

    let out = LookUp
        .call(&json!({"query": "bike", "closed": true}), &c)
        .await
        .unwrap();

    assert!(
        out.contains("[1] task \"Fix the bike chain\" [dropped]"),
        "the dropped item is found and marked: {out}"
    );
}

/// Without `"closed"`, the dropped item stays out — the default is live-only.
#[tokio::test]
async fn look_up_without_closed_keeps_dropped_items_out() {
    let c = ctx(Err(FetchError::NotFound));
    seed_closed(
        &c.deps.store,
        ItemKind::Task,
        "Fix the bike chain",
        ItemStatus::Dropped,
    )
    .await;

    let out = LookUp.call(&json!({"query": "bike"}), &c).await.unwrap();

    assert_eq!(out, "nothing stored matches that query.", "{out}");
}

/// `closed: true` brings the dropped item back but never the removed one: an
/// undone mis-filing or a merged-away duplicate must not reach the answer
/// (every other `include_closed` caller drops removed items too).
#[tokio::test]
async fn look_up_closed_never_brings_back_removed_items() {
    let c = ctx(Err(FetchError::NotFound));
    seed_closed(
        &c.deps.store,
        ItemKind::Task,
        "Fix the bike chain",
        ItemStatus::Dropped,
    )
    .await;
    seed_closed(
        &c.deps.store,
        ItemKind::Task,
        "Call the dentist",
        ItemStatus::Removed,
    )
    .await;

    let out = LookUp
        .call(&json!({"query": "the", "closed": true}), &c)
        .await
        .unwrap();

    assert!(
        out.contains("[1] task \"Fix the bike chain\" [dropped]"),
        "the dropped item comes back: {out}"
    );
    assert!(
        !out.contains("Call the dentist") && !out.contains("[removed]"),
        "the removed item stays out: {out}"
    );
}

/// `look_up` needs a non-empty query.
#[tokio::test]
async fn look_up_needs_a_non_empty_query() {
    let c = ctx(Err(FetchError::NotFound));
    assert!(LookUp.call(&json!({}), &c).await.is_err());
    assert!(LookUp.call(&json!({"query": "   "}), &c).await.is_err());
}

#[tokio::test]
async fn look_up_says_when_nothing_matches() {
    let c = ctx(Err(FetchError::NotFound));
    seed(
        &c.deps.store,
        ItemKind::Note,
        "Milk",
        "",
        Sensitivity::Normal,
    )
    .await;

    let out = LookUp
        .call(&json!({"query": "zzz-nonexistent"}), &c)
        .await
        .unwrap();

    assert_eq!(out, "nothing stored matches that query.");
}

/// An embedder that returns the same vector `[1, 0]` for every text.
struct ConstantEmbedder;

#[async_trait]
impl Embedder for ConstantEmbedder {
    fn model(&self) -> &str {
        "const"
    }
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, ModelError> {
        Ok(vec![vec![1.0, 0.0]; texts.len()])
    }
}

/// With an embedder, `look_up` carries the query vector, so a semantically close
/// item with no shared words is found.
#[tokio::test]
async fn look_up_finds_semantically_close_items() {
    let mut c = ctx(Err(FetchError::NotFound));
    let zork = seed(
        &c.deps.store,
        ItemKind::Note,
        "Zork",
        "",
        Sensitivity::Normal,
    )
    .await;
    c.deps
        .store
        .set_embedding(zork, "const", "Zork\n", &[0.9, 0.1])
        .await
        .unwrap();
    c.deps.embedder = Some(Arc::new(ConstantEmbedder));

    let out = LookUp
        .call(&json!({"query": "pick up groceries"}), &c)
        .await
        .unwrap();

    assert!(out.contains("Zork"), "the vector search found it: {out}");
}

/// `look_up` with `changed: true` bounds by last-change time: a 14-day window
/// returns an item updated 3 days ago (created 40 days ago) with both dates on
/// its line, and leaves out one last changed 20 days ago.
#[tokio::test]
async fn look_up_changed_bounds_by_last_change_and_shows_dates() {
    let c = ctx(Err(FetchError::NotFound));
    let now = c.deps.clock.now();
    let tz = c.deps.clock.time_zone();
    let three_days_ago = now
        .checked_sub(jiff::SignedDuration::from_hours(3 * 24))
        .unwrap();
    let twenty_days_ago = now
        .checked_sub(jiff::SignedDuration::from_hours(20 * 24))
        .unwrap();
    let forty_days_ago = now
        .checked_sub(jiff::SignedDuration::from_hours(40 * 24))
        .unwrap();

    // Created 40 days ago, then updated 3 days ago.
    let mut draft = ItemDraft::new(ItemKind::Note, "Renamed note");
    draft.body = "details".to_string();
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft,
            reason: "test".to_string(),
        }],
        role: None,
        model: None,
    };
    let id = c
        .deps
        .store
        .apply(set, forty_days_ago)
        .await
        .unwrap()
        .created(0)
        .unwrap();
    let touch = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id,
            patch: letopis_core::change::ItemPatch {
                title: Some("Renamed note".to_string()),
                ..letopis_core::change::ItemPatch::default()
            },
            reason: "test".to_string(),
        }],
        role: None,
        model: None,
    };
    c.deps.store.apply(touch, three_days_ago).await.unwrap();

    // Another item last changed 20 days ago - outside the 14-day window.
    let mut draft2 = ItemDraft::new(ItemKind::Note, "Old note");
    draft2.body = "stale".to_string();
    let set2 = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft: draft2,
            reason: "test".to_string(),
        }],
        role: None,
        model: None,
    };
    c.deps.store.apply(set2, twenty_days_ago).await.unwrap();

    let today = now.to_zoned_datetime(tz.clone()).date();
    let since = today
        .checked_sub(jiff::Span::new().days(14))
        .unwrap()
        .to_string();
    let until = today.to_string();

    let out = LookUp
        .call(
            &json!({"query": "note", "changed": true, "since": since, "until": until}),
            &c,
        )
        .await
        .unwrap();

    let changed_date = three_days_ago.to_zoned_datetime(tz.clone()).date();
    let created_date = forty_days_ago.to_zoned_datetime(tz).date();
    assert!(
        out.contains("Renamed note"),
        "recently changed item is found: {out}"
    );
    assert!(
        out.contains(&format!("changed {changed_date}")),
        "shows last-changed date: {out}"
    );
    assert!(
        out.contains(&format!("created {created_date}")),
        "shows created date when different: {out}"
    );
    assert!(
        !out.contains("Old note"),
        "item changed outside the window is left out: {out}"
    );
}

/// In changed mode the window is the filter, not the query: a mismatched query
/// and a missing query both return the items changed in the window.
#[tokio::test]
async fn look_up_changed_ignores_query() {
    let c = ctx(Err(FetchError::NotFound));
    let now = c.deps.clock.now();
    let tz = c.deps.clock.time_zone();
    let three_days_ago = now
        .checked_sub(jiff::SignedDuration::from_hours(3 * 24))
        .unwrap();
    let twenty_days_ago = now
        .checked_sub(jiff::SignedDuration::from_hours(20 * 24))
        .unwrap();

    let mut draft = ItemDraft::new(ItemKind::Note, "Renamed note");
    draft.body = "details".to_string();
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft,
            reason: "test".to_string(),
        }],
        role: None,
        model: None,
    };
    c.deps.store.apply(set, three_days_ago).await.unwrap();

    let mut old = ItemDraft::new(ItemKind::Note, "Old note");
    old.body = "stale".to_string();
    let set2 = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft: old,
            reason: "test".to_string(),
        }],
        role: None,
        model: None,
    };
    c.deps.store.apply(set2, twenty_days_ago).await.unwrap();

    let today = now.to_zoned_datetime(tz.clone()).date();
    let since = today
        .checked_sub(jiff::Span::new().days(14))
        .unwrap()
        .to_string();
    let until = today.to_string();

    // A query that does not match the title still returns the changed item.
    let out = LookUp
        .call(
            &json!({"query": "notes", "changed": true, "since": since, "until": until}),
            &c,
        )
        .await
        .unwrap();
    assert!(
        out.contains("Renamed note"),
        "mismatched query still returns: {out}"
    );
    assert!(!out.contains("Old note"), "outside window stays out: {out}");

    // No query at all also works in changed mode.
    let out2 = LookUp
        .call(
            &json!({"changed": true, "since": since, "until": until}),
            &c,
        )
        .await
        .unwrap();
    assert!(
        out2.contains("Renamed note"),
        "no query still returns: {out2}"
    );
}

/// The changed-mode fallback — a window with nothing in it — shows exactly the
/// shown limit's worth of items with no cut line: the cut line appears only above
/// the limit, so at exactly 20 the list stands complete.
#[tokio::test]
async fn look_up_changed_fallback_at_exactly_twenty_has_no_cut_line() {
    let c = ctx(Err(FetchError::NotFound));
    for n in 1..=20 {
        seed(
            &c.deps.store,
            ItemKind::Note,
            &format!("Note {n}"),
            "",
            Sensitivity::Normal,
        )
        .await;
    }
    let now = c.deps.clock.now();
    let tz = c.deps.clock.time_zone();
    let today = now.to_zoned_datetime(tz.clone()).date();
    let since = today
        .checked_sub(jiff::Span::new().days(30))
        .unwrap()
        .to_string();
    let until = today
        .checked_sub(jiff::Span::new().days(15))
        .unwrap()
        .to_string();

    let out = LookUp
        .call(
            &json!({"changed": true, "since": since, "until": until}),
            &c,
        )
        .await
        .unwrap();

    assert!(
        out.contains("nothing in that window; unfiltered results:"),
        "the empty window falls back to all items: {out}"
    );
    assert!(
        !out.contains("(20 of"),
        "exactly the shown limit carries no cut line: {out}"
    );
    assert!(out.contains("[20]"), "all twenty items are shown: {out}");
}
