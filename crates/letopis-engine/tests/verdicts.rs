//! The verdicts per candidate: the engine applies
//! the model's verdicts in code — order decided by comparing dates, older news never
//! overwriting a newer fact, repeats as evidence, pauses never dropped.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use letopis_core::capture::{CaptureKind, CaptureSource, CaptureStatus, NewCapture};
use letopis_core::change::ItemDraft;
use letopis_core::item::{ItemKind, ItemStatus, Sensitivity};
use letopis_core::model::Role;
use letopis_core::ports::{CaptureRepo, Clock, ItemQuery, ItemRead, MentionRepo, SearchQuery};
use letopis_engine::quick_pass::QuickPass;
use letopis_engine::receipt;
use letopis_testkit::filing::{FilingItem, FilingReply};
use letopis_testkit::fixtures::{sofia, ts};
use serde_json::{Value, json};

/// A reply that files nothing new and carries only the given verdicts.
fn verdict_reply(verdicts: Value) -> Value {
    FilingReply::new("capture")
        .verdicts(verdicts)
        .met(json!([]))
        .build()
}

/// A reply that files one new item of `kind` titled `title` with `details`.
fn create_reply(kind: &str, title: &str, details: &str) -> Value {
    FilingReply::new("capture")
        .item(FilingItem::new(kind, title).details(Some(details)))
        .verdicts(json!([]))
        .met(json!([]))
        .build()
}

/// 1. "The LG never arrived" → `ends`: the item is closed with a dated line, kept in
/// history, and out of the recall (the answer search) — never rewritten as if it never
/// was.
#[tokio::test]
async fn ends_closes_the_item_with_a_dated_line() {
    let tb = Testbed::new();
    let hp = tb.seed(ItemKind::Intention, "LG printer").await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "ends", "details": "ordered; never arrived", "price": null}
        ])),
    );
    let id = tb.save_enriched_capture("the LG never arrived").await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    let item = tb.store.item(hp).await.unwrap().expect("the item");
    assert_eq!(item.status, ItemStatus::Dropped, "ends closes it");
    assert!(
        item.body.contains("ordered; never arrived (2026-12-08)"),
        "the dated past-tense line: {}",
        item.body
    );
    assert!(
        outcome
            .summary
            .closed
            .iter()
            .any(|line| line.contains("LG printer")),
        "the receipt says it closed: {:?}",
        outcome.summary.closed
    );
    let hits = letopis_engine::recall::search(
        &tb.deps(),
        &SearchQuery {
            text: "LG".to_string(),
            limit: 10,
            ..SearchQuery::default()
        },
        Sensitivity::Normal,
    )
    .await
    .unwrap();
    assert!(
        hits.is_empty(),
        "a closed item is out of the recall (the answer search): {hits:?}"
    );
}

/// 2. "Given up for now, when I have money" → `pauses`: strength someday plus the
/// condition, the item stays open — never dropped.
#[tokio::test]
async fn pauses_keeps_the_item_open_as_a_someday_want() {
    let tb = Testbed::new();
    let telescope = tb.seed(ItemKind::Intention, "Compact telescope").await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "pauses", "details": "when I have money", "price": null}
        ])),
    );
    let id = tb
        .save_enriched_capture("given up on the telescope for now, when I have money")
        .await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let item = tb.store.item(telescope).await.unwrap().expect("the item");
    assert_eq!(item.status, ItemStatus::Open, "pauses never drops");
    assert_eq!(item.strength, Some(letopis_core::item::Strength::Someday));
    assert_eq!(item.waiting_on.as_deref(), Some("when I have money"));
}

/// 3. Four wants that are already stored → four updates, nothing new ("4 wants then
/// 4 links": 4 updates, 0 creates).
#[tokio::test]
async fn four_wants_update_four_items_and_create_nothing() {
    let tb = Testbed::new();
    for title in [
        "Compact telescope",
        "Home trainer",
        "Bike rack",
        "Standing desk",
    ] {
        tb.seed(ItemKind::Intention, title).await;
    }
    let verdicts: Vec<Value> = (1..=4)
        .map(|n| json!({"item": n, "verdict": "changes", "details": "still wanted", "price": null}))
        .collect();
    tb.models
        .answer_json(Role::QuickPass, verdict_reply(json!(verdicts)));
    let id = tb
        .save_enriched_capture("still want the telescope, the trainer, the rack and the desk")
        .await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    assert!(outcome.run.is_some(), "the four updates were applied");
    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    assert_eq!(items.len(), 4, "4 updates, 0 new items");
    for item in &items {
        assert_eq!(
            item.body, "still wanted",
            "\"{}\" carries the new value",
            item.title
        );
    }
}

/// 4. An imported old note vs a newer fact: the message
/// was said before the item's last change, so its value never overwrites the newer one —
/// it is kept as an "(earlier, date: …)" bracket.
#[tokio::test]
async fn an_imported_old_note_never_overwrites_a_newer_fact() {
    let tb = Testbed::new();
    let price = tb
        .seed_with_body(ItemKind::Note, "Telescope price", "now 450 €")
        .await;
    // An import said in November, before the item's last change in December.
    tb.clock.set(ts("2026-11-01T08:00:00Z"));
    let saved = tb
        .store
        .save_capture(
            NewCapture {
                source: CaptureSource::Import,
                kind: CaptureKind::Text,
                raw_text: "telescope was 180 € in november".to_string(),
                files: Vec::new(),
                said_at: ts("2026-11-01T08:00:00Z"),
                channel: None,
                imported_from: Some("old-notes.md".to_string()),
                sensitivity: Sensitivity::Normal,
            },
            ts("2026-11-01T08:00:00Z"),
        )
        .await
        .unwrap();
    tb.store
        .set_enrichment(saved.id, &Default::default())
        .await
        .unwrap();
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "changes", "details": "180 € in november", "price": null}
        ])),
    );

    QuickPass::new(tb.deps()).file(saved.id).await.unwrap();

    let item = tb.store.item(price).await.unwrap().expect("the item");
    assert!(
        item.body.starts_with("now 450 €"),
        "the newer value stands: {}",
        item.body
    );
    assert!(
        item.body
            .contains("(earlier, 2026-11-01: 180 € in november)"),
        "the older news is kept as history: {}",
        item.body
    );
    assert_eq!(item.status, ItemStatus::Open, "nothing was closed");
}

/// 5. `repeats` is evidence: no new item, one mention recorded, and the
/// `item_captures` row links the capture — the "mentioned 4 times" signal.
#[tokio::test]
async fn repeats_is_evidence_a_mention_and_a_capture_link() {
    let tb = Testbed::new();
    let telescope = tb.seed(ItemKind::Intention, "Compact telescope").await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "repeats", "details": null, "price": null}
        ])),
    );
    let id = tb
        .save_enriched_capture("still want the compact telescope")
        .await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let stats = tb.store.mention_stats(&[telescope]).await.unwrap();
    assert_eq!(stats.len(), 1, "one mention recorded");
    assert_eq!(stats[0].count, 1);
    let item = tb.store.item(telescope).await.unwrap().expect("the item");
    assert!(
        item.captures.contains(&id),
        "the item_captures row links the capture"
    );
    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    assert_eq!(items.len(), 1, "repeats files nothing new");
}

/// 6. A verdict naming a number that is not in the list is refused and gets the one
/// repair attempt (R13), like any other invalid reply.
#[tokio::test]
async fn a_bad_verdict_number_gets_one_repair_attempt() {
    let tb = Testbed::new();
    let telescope = tb.seed(ItemKind::Intention, "Compact telescope").await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 99, "verdict": "unrelated", "details": null, "price": null}
        ])),
    );
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "unrelated", "details": null, "price": null}
        ])),
    );
    let id = tb
        .save_enriched_capture("random talk about the telescope")
        .await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    assert_eq!(
        tb.models.requests_for(Role::QuickPass).len(),
        2,
        "one repair attempt"
    );
    assert_eq!(tb.load(id).await.status, CaptureStatus::Filed);
    let item = tb.store.item(telescope).await.unwrap().expect("the item");
    assert_eq!(item.status, ItemStatus::Open, "unrelated changes nothing");
}

/// An `unrelated` verdict does not mark the item touched — a later
/// verdict on the same number still applies: the `changes` details land
/// in the body.
#[tokio::test]
async fn an_unrelated_verdict_does_not_block_a_later_change() {
    let tb = Testbed::new();
    let hp = tb.seed(ItemKind::Intention, "LG printer").await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "unrelated", "details": null, "price": null},
            {"item": 1, "verdict": "changes", "details": "the queue is full", "price": null}
        ])),
    );
    let id = tb.save_enriched_capture("the LG never arrived").await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let item = tb.store.item(hp).await.unwrap().expect("the item");
    assert!(
        item.body.contains("the queue is full"),
        "the second verdict's details land in the body: {}",
        item.body
    );
}

/// 7. The date guard compares against the newest time the
/// item was **stated**, not the apply time. A is said at 10:00:00 and applied at
/// 10:00:30 (the model takes time); B is said at 10:00:10 — after A was said, before A
/// was applied. B's `ends` is newer news than A's item and applies: the old data
/// failure ("want LG", 20 s later "never mind") must not refuse the second message.
#[tokio::test]
async fn a_message_said_while_an_earlier_one_is_being_filed_is_newer_news() {
    let tb = Testbed::new();
    // A: said at 10:00:00, filed (applied) at 10:00:30 — the item's updated_at is the
    // apply time, half a minute after A was said.
    let a = tb
        .save_capture_at(
            "I want an LG printer",
            Sensitivity::Normal,
            ts("2026-12-08T10:00:00Z"),
        )
        .await;
    tb.clock.set(ts("2026-12-08T10:00:30Z"));
    tb.models
        .answer_json(Role::QuickPass, create_reply("intention", "LG printer", ""));
    QuickPass::new(tb.deps()).file(a).await.unwrap();
    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    let hp = items
        .iter()
        .find(|item| item.title == "LG printer")
        .expect("A filed the item")
        .id;

    // B: said at 10:00:10 — between A's said time and A's apply time.
    let b = tb
        .save_capture_at(
            "never mind the LG",
            Sensitivity::Normal,
            ts("2026-12-08T10:00:10Z"),
        )
        .await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "ends", "details": "never mind", "price": null}
        ])),
    );
    QuickPass::new(tb.deps()).file(b).await.unwrap();

    let item = tb.store.item(hp).await.unwrap().expect("the item");
    assert_eq!(
        item.status,
        ItemStatus::Dropped,
        "B's ends applied: the item's newest stated time is A's said_at, and B is newer"
    );
}

/// 8. An import filed today must not block later history: the import was
/// said in 2023 and filed (applied) now, 2026 — a message said in 2024 is newer news
/// than the item, and its `changes` applies (the old code compared against the apply
/// time and refused every later message).
#[tokio::test]
async fn an_import_filed_today_does_not_block_later_history() {
    let tb = Testbed::new();
    // The import: said in 2023, filed (applied) at the clock's now — 2026.
    let import = tb
        .store
        .save_capture(
            NewCapture {
                source: CaptureSource::Import,
                kind: CaptureKind::Text,
                raw_text: "the telescope was 180 €".to_string(),
                files: Vec::new(),
                said_at: ts("2023-05-01T08:00:00Z"),
                channel: None,
                imported_from: Some("old-notes.md".to_string()),
                sensitivity: Sensitivity::Normal,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
    tb.store
        .set_enrichment(import.id, &Default::default())
        .await
        .unwrap();
    tb.models.answer_json(
        Role::QuickPass,
        create_reply("note", "Telescope price", "180 €"),
    );
    QuickPass::new(tb.deps()).file(import.id).await.unwrap();
    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    let note = items
        .iter()
        .find(|item| item.title == "Telescope price")
        .expect("the import filed the note")
        .id;

    // A message said in 2024: newer news than the 2023 import, older than its apply.
    let later = tb
        .save_capture_at(
            "the telescope is now 450 €",
            Sensitivity::Normal,
            ts("2024-06-01T08:00:00Z"),
        )
        .await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "changes", "details": "450 €", "price": null}
        ])),
    );
    QuickPass::new(tb.deps()).file(later).await.unwrap();

    let item = tb.store.item(note).await.unwrap().expect("the item");
    assert!(
        item.body.starts_with("450 €"),
        "the 2024 message changed the item: {}",
        item.body
    );
    assert!(
        item.body.contains("earlier: 180 €"),
        "the old value is kept as a dated line: {}",
        item.body
    );
}

/// 9. `changes` keeps the **newest** 2 earlier lines, not the oldest 2:
///    with three earlier lines in the body, the one just before this change stays and
///    the oldest drops out (`take` kept the oldest).
#[tokio::test]
async fn changes_keeps_the_newest_earlier_lines() {
    let tb = Testbed::new();
    // An item whose body already carries three earlier lines, oldest first.
    let mut draft = ItemDraft::new(ItemKind::Note, "Telescope price");
    draft.body = "600 €\nearlier: 180 € (2026-11-01)\nearlier: 450 € (2026-11-15)\nearlier: 500 € (2026-12-01)".to_string();
    let id = tb.seed_draft(draft).await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "changes", "details": "700 €", "price": null}
        ])),
    );
    let capture = tb.save_enriched_capture("the telescope is now 700 €").await;

    QuickPass::new(tb.deps()).file(capture).await.unwrap();

    let item = tb.store.item(id).await.unwrap().expect("the item");
    assert!(
        item.body.starts_with("700 €"),
        "the new value stands: {}",
        item.body
    );
    assert!(
        item.body.contains("earlier: 500 €"),
        "the newest earlier line stays: {}",
        item.body
    );
    assert!(
        item.body.contains("earlier: 600 €"),
        "the value this change replaces is kept: {}",
        item.body
    );
    assert!(
        !item.body.contains("earlier: 180 €"),
        "the oldest line drops out: {}",
        item.body
    );
}

/// 10. A price-only change writes "earlier: price …": the old price is
///     kept as a dated line in the body, not lost when the price field is replaced.
#[tokio::test]
async fn a_price_only_change_keeps_the_old_price() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Note, "Telescope price");
    draft.body = "the telescope at the shop".to_string();
    draft.price = Some("180 €".to_string());
    let id = tb.seed_draft(draft).await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "changes", "details": null, "price": "450 €"}
        ])),
    );
    let capture = tb.save_enriched_capture("the telescope is 450 € now").await;

    QuickPass::new(tb.deps()).file(capture).await.unwrap();

    let item = tb.store.item(id).await.unwrap().expect("the item");
    assert_eq!(item.price.as_deref(), Some("450 €"), "the new price stands");
    assert!(
        item.body.contains("earlier: price 180 € (2026-12-08)"),
        "the old price is kept as a dated line: {}",
        item.body
    );
    assert!(
        item.body.starts_with("the telescope at the shop"),
        "the body text stands: {}",
        item.body
    );
}

/// 11. "4 wants then 4 links": four stored wants and a message with
///     four links — each verdict carries its link, four urls set on the four wants,
///     nothing new created.
#[tokio::test]
async fn four_wants_then_four_links_sets_four_urls_and_creates_nothing() {
    let tb = Testbed::new();
    let titles = [
        "Compact telescope",
        "Home trainer",
        "Bike rack",
        "Standing desk",
    ];
    for title in titles {
        tb.seed(ItemKind::Intention, title).await;
    }
    let urls = [
        "https://shop.example/telescope",
        "https://shop.example/trainer",
        "https://shop.example/rack",
        "https://shop.example/desk",
    ];
    let message = format!(
        "I want these: {} {} {} {}",
        urls[0], urls[1], urls[2], urls[3]
    );
    // The model maps each link to the want it belongs to; the verdicts carry only the
    // links (which number gets which link is the model's job — the engine sets what
    // the shown URLs say).
    let verdicts: Vec<Value> = urls
        .iter()
        .enumerate()
        .map(|(at, url)| {
            json!({"item": at + 1, "verdict": "changes", "details": null, "price": null, "url": url})
        })
        .collect();
    tb.models
        .answer_json(Role::QuickPass, verdict_reply(json!(verdicts)));
    let id = tb.save_enriched_capture(&message).await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    assert!(outcome.run.is_some(), "the four url updates were applied");
    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    assert_eq!(items.len(), 4, "4 updates, 0 new items");
    let mut got: Vec<String> = items.iter().filter_map(|item| item.url.clone()).collect();
    got.sort();
    let mut want: Vec<String> = urls.iter().map(|url| (*url).to_string()).collect();
    want.sort();
    assert_eq!(got, want, "the four links set on the four wants");
    for item in &items {
        assert!(item.url.is_some(), "\"{}\" carries its link", item.title);
    }
}

/// 12. (R12) A verdict link the model was not shown never reaches the
///     store: dropped with a warning, the item's url untouched.
#[tokio::test]
async fn a_verdict_link_the_model_was_not_shown_is_dropped() {
    let tb = Testbed::new();
    let telescope = tb.seed(ItemKind::Intention, "Compact telescope").await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "changes", "details": null, "price": null,
             "url": "https://shop.example/made-up"}
        ])),
    );
    // The message carries no link at all.
    let id = tb.save_enriched_capture("I want a compact telescope").await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    let item = tb.store.item(telescope).await.unwrap().expect("the item");
    assert_eq!(item.url, None, "the unshown link never reached the store");
    assert!(
        outcome
            .summary
            .warnings
            .iter()
            .any(|warning| warning.contains("not in the message")),
        "the receipt warns: {:?}",
        outcome.summary.warnings
    );
}

/// 13. The mention is at the time the message was **said**, not the
///     apply time: a repeat said on the 5th and filed on the 8th (the model takes
///     time) records the mention at the 5th — the recency boost reads the latest
///     mention, and a late filing must not look fresh forever.
#[tokio::test]
async fn a_repeat_records_the_mention_at_the_said_time() {
    let tb = Testbed::new();
    let telescope = tb.seed(ItemKind::Intention, "Compact telescope").await;
    // Said on the 5th, filed at the clock's now — the 8th.
    let id = tb
        .save_capture_at(
            "still want the compact telescope",
            Sensitivity::Normal,
            ts("2026-12-05T08:00:00Z"),
        )
        .await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "repeats", "details": null, "price": null}
        ])),
    );

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let stats = tb.store.mention_stats(&[telescope]).await.unwrap();
    assert_eq!(stats.len(), 1, "one mention recorded");
    assert_eq!(
        stats[0].latest,
        ts("2026-12-05T08:00:00Z"),
        "the mention is at the said time, not the apply time"
    );
}

/// 14. Verdicts are required but never fatal: a shown candidate the
///     reply leaves out gets the repair attempt; a repair that still leaves it out is
///     filled as `unrelated` with a warning — the filing succeeds, the item untouched.
#[tokio::test]
async fn missing_verdicts_are_repaired_then_filled_not_fatal() {
    let tb = Testbed::new();
    let telescope = tb.seed(ItemKind::Intention, "Compact telescope").await;
    // Two replies, both leaving the shown candidate without a verdict.
    tb.models
        .answer_json(Role::QuickPass, verdict_reply(json!([])));
    tb.models
        .answer_json(Role::QuickPass, verdict_reply(json!([])));
    let id = tb
        .save_enriched_capture("still want the compact telescope")
        .await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    assert_eq!(
        tb.models.requests_for(Role::QuickPass).len(),
        2,
        "one repair attempt"
    );
    let item = tb.store.item(telescope).await.unwrap().expect("the item");
    assert_eq!(item.status, ItemStatus::Open, "unrelated changes nothing");
    assert!(
        outcome
            .summary
            .notes
            .iter()
            .any(|note| note.contains("kept as unrelated")),
        "the internal note records the filled verdict: {:?}",
        outcome.summary.notes
    );
    assert!(
        outcome.summary.warnings.is_empty(),
        "auto-filled verdict is not an owner-facing warning: {:?}",
        outcome.summary.warnings
    );
}

/// 15. The repair attempt fixes the verdicts: the second reply covers
///     the candidate, its verdict applies (a mention for `repeats`), and no fill warning
///     is needed.
#[tokio::test]
async fn the_repair_attempt_brings_the_missing_verdict() {
    let tb = Testbed::new();
    let telescope = tb.seed(ItemKind::Intention, "Compact telescope").await;
    // First: no verdict. Second: the candidate gets `repeats`.
    tb.models
        .answer_json(Role::QuickPass, verdict_reply(json!([])));
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "repeats", "details": null, "price": null}
        ])),
    );
    let id = tb
        .save_enriched_capture("still want the compact telescope")
        .await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    assert_eq!(
        tb.models.requests_for(Role::QuickPass).len(),
        2,
        "one repair attempt"
    );
    let stats = tb.store.mention_stats(&[telescope]).await.unwrap();
    assert_eq!(stats.len(), 1, "the repaired verdict applied: one mention");
    assert!(
        outcome
            .summary
            .warnings
            .iter()
            .all(|warning| !warning.contains("kept as unrelated")),
        "no fill warning: {:?}",
        outcome.summary.warnings
    );
}

/// 16. (R14) The dated lines carry the **local** date, not the UTC one:
///     a capture said at 00:30 Sofia on the 8th (22:30Z on the 7th) is dated the 8th.
///     The old `utc_date` dated it the 7th.
#[tokio::test]
async fn a_capture_at_0030_sofia_gets_that_local_date() {
    let tb = Testbed::new();
    // The item is stored before the message, so the message is not older news.
    tb.clock.set(ts("2026-12-07T08:00:00Z"));
    let hp = tb.seed(ItemKind::Intention, "LG printer").await;
    // The message is said at 22:30Z on the 7th = 00:30 Sofia on the 8th.
    tb.clock.set(ts("2026-12-07T23:00:00Z"));
    let id = tb
        .save_capture_at(
            "the LG never arrived",
            Sensitivity::Normal,
            ts("2026-12-07T22:30:00Z"),
        )
        .await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "ends", "details": "never arrived", "price": null}
        ])),
    );

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let item = tb.store.item(hp).await.unwrap().expect("the item");
    assert_eq!(item.status, ItemStatus::Dropped, "ends closes it");
    assert!(
        item.body.contains("never arrived (2026-12-08)"),
        "the dated line carries the Sofia local date, not the UTC one: {}",
        item.body
    );
}

/// 17. One change per item per filing: two verdicts on one number keep
///     the first and the dropped one is logged — the receipt shows nothing about it. Here `repeats` (evidence, no body change) stands and the later
///     `changes` is dropped.
#[tokio::test]
async fn a_duplicate_verdict_keeps_the_first_and_stays_off_the_receipt() {
    let tb = Testbed::new();
    let telescope = tb.seed(ItemKind::Intention, "Compact telescope").await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "repeats", "details": null, "price": null},
            {"item": 1, "verdict": "changes", "details": "changed value", "price": null}
        ])),
    );
    let id = tb
        .save_enriched_capture("still want the compact telescope")
        .await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    let item = tb.store.item(telescope).await.unwrap().expect("the item");
    assert_eq!(item.status, ItemStatus::Open, "the item is unchanged");
    assert!(
        item.body.is_empty(),
        "the dropped `changes` did not rewrite the body: {}",
        item.body
    );
    let stats = tb.store.mention_stats(&[telescope]).await.unwrap();
    assert_eq!(stats.len(), 1, "the first verdict (repeats) applied");
    assert!(
        !outcome
            .summary
            .warnings
            .iter()
            .any(|warning| warning.contains("second one was dropped")),
        "the dropped verdict is a log line, not a receipt warning: {:?}",
        outcome.summary.warnings
    );
    let receipt =
        receipt::receipt_text(&tb.load(id).await, &outcome, &[], tb.clock.now(), &sofia());
    assert!(
        !receipt.contains('⚠'),
        "the receipt carries no warning: {receipt}"
    );
}

/// 18. Fulfilment comes only as the model's
///     `acquired` verdict: the item is `Achieved`, not `Dropped` (an intention has no
///     `Done`). An `ends` verdict whose details say the same thing closes the generic
///     way — `Dropped` — phrases are never matched in code. The control — "never
///     arrived" — stays `Dropped` (test 1).
#[tokio::test]
async fn acquisition_closes_an_intention_only_through_the_acquired_verdict() {
    let tb = Testbed::new();
    let telescope = tb.seed(ItemKind::Intention, "Compact telescope").await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "acquired", "details": "I already have it", "price": null}
        ])),
    );
    let id = tb
        .save_enriched_capture("the telescope — I already have it")
        .await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let item = tb.store.item(telescope).await.unwrap().expect("the item");
    assert_eq!(
        item.status,
        ItemStatus::Achieved,
        "the acquired verdict closes the want as achieved: {:?}",
        item.status
    );
}

/// An `ends` verdict whose details say "I already have it" no longer closes
/// as Achieved — the phrase is not matched in code; the generic end of an intention is
/// `Dropped`, and fulfilment must come as the `acquired` verdict.
#[tokio::test]
async fn an_ends_verdict_with_an_acquisition_phrase_closes_generically() {
    let tb = Testbed::new();
    let telescope = tb.seed(ItemKind::Intention, "Compact telescope").await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "ends", "details": "I already have it", "price": null}
        ])),
    );
    let id = tb
        .save_enriched_capture("the telescope — I already have it")
        .await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let item = tb.store.item(telescope).await.unwrap().expect("the item");
    assert_eq!(
        item.status,
        ItemStatus::Dropped,
        "ends closes the generic way: {:?}",
        item.status
    );
}

/// 19. A price-only `changes` rebuilds the body: the value text
///     stands, the existing "earlier:" lines are kept once (not duplicated), and the
///     price line goes on its own line. The exact resulting text, not `contains`.
#[tokio::test]
async fn a_price_only_change_rebuilds_the_body_exactly() {
    let tb = Testbed::new();
    // A body that already carries two earlier lines, and a price.
    let mut draft = ItemDraft::new(ItemKind::Note, "Telescope price");
    draft.body = "600 €\nearlier: 180 € (2026-11-01)\nearlier: 450 € (2026-11-15)".to_string();
    draft.price = Some("500 €".to_string());
    let id = tb.seed_draft(draft).await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "changes", "details": null, "price": "700 €"}
        ])),
    );
    let capture = tb.save_enriched_capture("the telescope is 700 € now").await;

    QuickPass::new(tb.deps()).file(capture).await.unwrap();

    let item = tb.store.item(id).await.unwrap().expect("the item");
    assert_eq!(item.price.as_deref(), Some("700 €"), "the new price stands");
    assert_eq!(
        item.body,
        "600 €\nearlier: 180 € (2026-11-01)\nearlier: 450 € (2026-11-15)\nearlier: price 500 € (2026-12-08)",
        "the body is the value, the earlier lines once each, then the price line, each on its own line"
    );
}

/// 20. The "earlier:" line carries the date the old value was
///     **stated** — the moment the date guard compared — not the apply time: the item
///     is filed from a capture said 2026-12-01 (applied 2026-12-08), then a price-only
///     change dates the kept old price 2026-12-01.
#[tokio::test]
async fn the_earlier_line_is_dated_with_the_stated_time() {
    let tb = Testbed::new();
    // The item's capture: said 2026-12-01, saved (and the filing applied) 2026-12-08.
    let first = tb
        .save_capture_at(
            "the telescope is 600 €",
            Sensitivity::Normal,
            ts("2026-12-01T09:00:00Z"),
        )
        .await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "note", "title": "Telescope price", "details": "600 €",
                "person": null, "project": null, "strength": null,
                "waiting_on": null, "due": null, "url": null, "price": "600 €",
                "topics": []
            }],
            "people": [], "projects": [], "updates": [], "verdicts": [], "met": [],
            "preferences": [], "word_fixes": []
        }),
    );
    QuickPass::new(tb.deps()).file(first).await.unwrap();

    // A price-only change said 2026-12-08 (the clock): newer news than the stated
    // 2026-12-01, so it applies.
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "changes", "details": null, "price": "700 €"}
        ])),
    );
    let second = tb.save_enriched_capture("the telescope is 700 € now").await;
    QuickPass::new(tb.deps()).file(second).await.unwrap();

    let item = tb
        .store
        .list_items(&ItemQuery::default())
        .await
        .unwrap()
        .into_iter()
        .find(|item| item.title == "Telescope price")
        .expect("the item");
    assert_eq!(item.price.as_deref(), Some("700 €"), "the new price stands");
    assert_eq!(
        item.body, "600 €\nearlier: price 600 € (2026-12-01)",
        "the earlier line carries the stated date, not the apply date"
    );
}

/// The Home Furnishing body before the filing.
const HOME_FURNISHING: &str = "Furnishing the old farmhouse: furniture, lighting and electronics. Not finished: the hallway, some things for the bedroom, the balcony (none yet; balcony work paused while awaiting permit, until 2028), and the garage (now just 2 carts and secondary storage racks).";

/// The new fact the message adds.
const OFFICE_NEED: &str = "The garage needs shelf brackets and pegboard panels to reduce mess.";

/// An `adds` verdict reply for item 1.
fn adds_reply(details: &str) -> Value {
    verdict_reply(json!([
        {"item": 1, "verdict": "adds", "details": details, "price": null}
    ]))
}

/// An `adds` on Home Furnishing keeps the whole earlier
/// body and puts the new fact on its own line after it — no "earlier:" line, nothing lost.
#[tokio::test]
async fn adds_keeps_the_stored_body_and_appends_the_new_line() {
    let tb = Testbed::new();
    let id = tb
        .seed_with_body(ItemKind::Project, "Home Furnishing", HOME_FURNISHING)
        .await;
    tb.models
        .answer_json(Role::QuickPass, adds_reply(OFFICE_NEED));
    let capture = tb
        .save_enriched_capture(
            "I want to get some shelf brackets and pegboard panels for my garage",
        )
        .await;

    let outcome = QuickPass::new(tb.deps()).file(capture).await.unwrap();

    let item = tb.store.item(id).await.unwrap().expect("the item");
    assert_eq!(item.body, format!("{HOME_FURNISHING}\n{OFFICE_NEED}"));
    assert!(!item.body.contains("earlier:"), "{}", item.body);
    assert!(item.body.contains("2028") && item.body.contains("storage racks"));
    assert_eq!(outcome.summary.updated, vec!["Home Furnishing".to_string()]);
}

/// with a summary block the new line goes after it, before the first
/// "earlier:" line, and the block stays byte for byte.
#[tokio::test]
async fn adds_keeps_a_summary_block_byte_for_byte() {
    let tb = Testbed::new();
    let block =
        "<!-- summary -->\r\nThe flat is half done.  \n\n  Kitchen waits.\n<!-- /summary -->";
    let body = format!("{block}\n{HOME_FURNISHING}\nearlier: old text (2026-12-01)");
    let id = tb
        .seed_with_body(ItemKind::Project, "Home Furnishing", &body)
        .await;
    tb.models
        .answer_json(Role::QuickPass, adds_reply(OFFICE_NEED));
    let capture = tb.save_enriched_capture("panels for the office").await;

    QuickPass::new(tb.deps()).file(capture).await.unwrap();

    let item = tb.store.item(id).await.unwrap().expect("the item");
    assert!(
        item.body.starts_with(block),
        "the block is untouched: {}",
        item.body
    );
    assert_eq!(
        item.body,
        format!("{block}\n{HOME_FURNISHING}\n{OFFICE_NEED}\nearlier: old text (2026-12-01)")
    );
}

/// The same `adds` twice changes nothing the second time.
#[tokio::test]
async fn the_same_adds_twice_changes_nothing_the_second_time() {
    let tb = Testbed::new();
    let id = tb
        .seed_with_body(ItemKind::Project, "Home Furnishing", HOME_FURNISHING)
        .await;
    tb.models
        .answer_json(Role::QuickPass, adds_reply(OFFICE_NEED));
    let first = tb.save_enriched_capture("panels for the office").await;
    QuickPass::new(tb.deps()).file(first).await.unwrap();
    let after_first = tb.store.item(id).await.unwrap().expect("the item").body;

    tb.models
        .answer_json(Role::QuickPass, adds_reply(OFFICE_NEED));
    let second = tb
        .save_enriched_capture("panels for the office again")
        .await;
    let outcome = QuickPass::new(tb.deps()).file(second).await.unwrap();

    let item = tb.store.item(id).await.unwrap().expect("the item");
    assert_eq!(item.body, after_first, "the second add is a no-op");
    assert_eq!(item.body.matches(OFFICE_NEED).count(), 1);
    assert!(
        outcome.summary.updated.is_empty(),
        "{:?}",
        outcome.summary.updated
    );
}

/// `changes` still replaces the value and keeps the old one as an
/// "earlier:" line (the existing behaviour, side by side with `adds`).
#[tokio::test]
async fn changes_still_replaces_and_keeps_an_earlier_line() {
    let tb = Testbed::new();
    let id = tb
        .seed_with_body(ItemKind::Project, "Home Furnishing", "the old value")
        .await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "changes", "details": "the new value", "price": null}
        ])),
    );
    let capture = tb.save_enriched_capture("it is the new value now").await;

    QuickPass::new(tb.deps()).file(capture).await.unwrap();

    let item = tb.store.item(id).await.unwrap().expect("the item");
    assert!(
        item.body
            .starts_with("the new value\nearlier: the old value ("),
        "{}",
        item.body
    );
}
