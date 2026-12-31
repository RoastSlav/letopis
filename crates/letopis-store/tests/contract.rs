//! The store contract against PostgreSQL. Needs LETOPIS_TEST_DATABASE_URL (see AGENTS.md);
//! without it every test prints "skipped" and passes.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for library code (same reason as the testkit's crate-level allow)"
)]

use jiff::Timestamp;
use letopis_core::capture::{CaptureKind, CaptureSource, FileRef, NewCapture};
use letopis_core::change::{ChangeOp, ChangeSet, ItemPatch, ItemRef, Relation, RunKind};
use letopis_core::ids::{CaptureId, ItemId};
use letopis_core::item::{ItemKind, Sensitivity, Topic};
use letopis_core::ports::{CaptureRepo, ItemQuery, ItemRead, KnowledgeWrite};
use letopis_store::PgStore;
use letopis_testkit::fixtures::{create, ts};

letopis_testkit::store_contract_tests!(PgStore::fresh_test_db());

/// Saves a plain text capture and returns its id.
async fn save_text(store: &PgStore, text: &str) -> CaptureId {
    store
        .save_capture(
            NewCapture {
                source: CaptureSource::Cli,
                kind: CaptureKind::Text,
                raw_text: text.to_string(),
                files: Vec::new(),
                said_at: ts("2026-12-08T10:00:00Z"),
                channel: None,
                imported_from: None,
                sensitivity: Sensitivity::Normal,
            },
            ts("2026-12-08T10:00:00Z"),
        )
        .await
        .unwrap()
        .id
}

/// `captures_by_ids`: one bulk query, in the order asked, skipping
/// unknown ids — what the filing reads the candidates' captures with for its date
/// guard. Postgres does not promise an order for `= ANY`, so this pins the re-sort.
#[tokio::test]
async fn captures_by_ids_returns_the_asked_order_skipping_unknown() {
    let Some(store) = PgStore::fresh_test_db().await else {
        eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
        return;
    };
    let a = save_text(&store, "first").await;
    let b = save_text(&store, "second").await;
    let missing = CaptureId::new();

    let found = store.captures_by_ids(&[b, missing, a]).await.unwrap();
    let ids: Vec<CaptureId> = found.iter().map(|capture| capture.id).collect();

    assert_eq!(ids, vec![b, a], "the order asked, unknown ids skipped");
    let none = store.captures_by_ids(&[]).await.unwrap();
    assert!(none.is_empty(), "an empty ask gets nothing");
}

/// Saves a plain text capture said at `said_at` and returns its id.
async fn save_text_at(store: &PgStore, text: &str, said_at: Timestamp) -> CaptureId {
    store
        .save_capture(
            NewCapture {
                source: CaptureSource::Cli,
                kind: CaptureKind::Text,
                raw_text: text.to_string(),
                files: Vec::new(),
                said_at,
                channel: None,
                imported_from: None,
                sensitivity: Sensitivity::Normal,
            },
            said_at,
        )
        .await
        .unwrap()
        .id
}

/// Files `title` with `topics` from the capture `capture`, then updates it from a
/// second capture, at the apply times `created_at`/`updated_at`. Returns the
/// item id.
async fn file_then_update(
    store: &PgStore,
    title: &str,
    topics: &[&str],
    capture: CaptureId,
    second: CaptureId,
    created_at: Timestamp,
    updated_at: Timestamp,
) -> ItemId {
    let created = store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: Some(capture),
                ops: vec![create(ItemKind::Note, title, topics)],
                role: None,
                model: None,
            },
            created_at,
        )
        .await
        .unwrap()
        .created(0)
        .unwrap();
    store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: Some(second),
                ops: vec![ChangeOp::Update {
                    id: created,
                    patch: ItemPatch {
                        body: Some("more".to_string()),
                        ..ItemPatch::default()
                    },
                    reason: "test fixture".into(),
                }],
                role: None,
                model: None,
            },
            updated_at,
        )
        .await
        .unwrap();
    created
}

/// The batched item reads keep the per-item reads' contract —
/// `items_by_id` in the order asked, unknown ids skipped and repeated ids repeated,
/// each item's topics in position order and its captures in said order; `list_items`
/// with `limit: 0` newest update first, every item equal to what `item` returns.
#[tokio::test]
async fn batched_item_reads_match_the_per_item_reads() {
    let Some(store) = PgStore::fresh_test_db().await else {
        eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
        return;
    };
    // Two captures per item, said at different times. The later-said one is saved
    // first, so the UUIDs (v7, time-ordered) sort the other way: id order is the
    // reverse of said order, and only `ORDER BY … c.said_at` passes.
    let a_late = save_text_at(&store, "a late", ts("2026-12-08T10:01:00Z")).await;
    let a_early = save_text_at(&store, "a early", ts("2026-12-08T10:00:00Z")).await;
    let b_late = save_text_at(&store, "b late", ts("2026-12-08T10:03:00Z")).await;
    let b_early = save_text_at(&store, "b early", ts("2026-12-08T10:02:00Z")).await;
    // Item `a`: topics y, x (position order is not alphabetical either); item `b`:
    // topic y, updated later so it leads the list.
    let a = file_then_update(
        &store,
        "A",
        &["y", "x"],
        a_late,
        a_early,
        ts("2026-12-08T11:00:00Z"),
        ts("2026-12-08T11:01:00Z"),
    )
    .await;
    let b = file_then_update(
        &store,
        "B",
        &["y"],
        b_late,
        b_early,
        ts("2026-12-08T11:02:00Z"),
        ts("2026-12-08T11:03:00Z"),
    )
    .await;

    let unknown = ItemId::new();
    let found = store.items_by_id(&[b, unknown, a, b]).await.unwrap();
    let ids: Vec<ItemId> = found.iter().map(|item| item.id).collect();
    assert_eq!(
        ids,
        vec![b, a, b],
        "the order asked, unknown skipped, repeats kept: {ids:?}"
    );
    let a_item = &found[1];
    assert_eq!(
        a_item.topics,
        vec![Topic::parse("y").unwrap(), Topic::parse("x").unwrap()],
        "topics in position order"
    );
    assert_eq!(
        a_item.captures,
        vec![a_early, a_late],
        "captures in said order, not id order"
    );
    let b_item = &found[0];
    assert_eq!(
        b_item.topics,
        vec![Topic::parse("y").unwrap()],
        "the single topic"
    );
    assert_eq!(
        b_item.captures,
        vec![b_early, b_late],
        "captures in said order, not id order"
    );

    let listed = store
        .list_items(&ItemQuery {
            limit: 0,
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    let listed_ids: Vec<ItemId> = listed.iter().map(|item| item.id).collect();
    assert_eq!(listed_ids, vec![b, a], "newest update first");
    for item in &listed {
        let single = store.item(item.id).await.unwrap();
        assert_eq!(
            single.as_ref(),
            Some(item),
            "the batched row equals the single read"
        );
    }
}

/// The `FileRef`s of `(sha256, name)` pairs, positions in the given order.
/// The column check wants 64 lowercase hex chars, so the short label is zero-padded.
fn file_refs(files: &[(&str, &str)]) -> Vec<FileRef> {
    files
        .iter()
        .enumerate()
        .map(|(index, (sha256, name))| FileRef {
            sha256: format!("{sha256:0>64}"),
            mime: "image/png".to_string(),
            name: Some((*name).to_string()),
            bytes: 10 + u64::try_from(index).unwrap(),
            duration_secs: None,
        })
        .collect()
}

/// Saves a text capture with the given files and returns its id.
async fn save_capture_with_files(store: &PgStore, text: &str, files: &[(&str, &str)]) -> CaptureId {
    store
        .save_capture(
            NewCapture {
                source: CaptureSource::Cli,
                kind: CaptureKind::Text,
                raw_text: text.to_string(),
                files: file_refs(files),
                said_at: ts("2026-12-08T10:00:00Z"),
                channel: None,
                imported_from: None,
                sensitivity: Sensitivity::Normal,
            },
            ts("2026-12-08T10:00:00Z"),
        )
        .await
        .unwrap()
        .id
}

/// The batched capture read keeps the asked order, skipping unknown
/// ids, and every capture's files keep their position order through the batched
/// file read — the same rows and order the per-row file read gave.
#[tokio::test]
async fn batched_capture_reads_keep_files_in_position_order() {
    let Some(store) = PgStore::fresh_test_db().await else {
        eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
        return;
    };
    // The files are saved in an order the shas do not sort the same way, so only
    // `ORDER BY … position` passes.
    let c1_files = [("bbb", "one.png"), ("aaa", "two.png")];
    let c2_files = [("ddd", "three.png"), ("ccc", "four.png")];
    let c1 = save_capture_with_files(&store, "first", &c1_files).await;
    let c2 = save_capture_with_files(&store, "second", &c2_files).await;
    let unknown = CaptureId::new();

    let found = store.captures_by_ids(&[c2, unknown, c1]).await.unwrap();
    let ids: Vec<CaptureId> = found.iter().map(|capture| capture.id).collect();
    assert_eq!(
        ids,
        vec![c2, c1],
        "the order asked, unknown ids skipped: {ids:?}"
    );
    assert_eq!(
        found[0].input.files,
        file_refs(&c2_files),
        "the first capture's files in position order"
    );
    assert_eq!(
        found[1].input.files,
        file_refs(&c1_files),
        "the second capture's files in position order"
    );
}

/// A `waits_for` link is stored and read back from both ends, and a
/// link from an item to itself is refused by the store — in code, not only by the
/// database's `from_id <> to_id` rule, so the error is a clean invalid input.
#[tokio::test]
async fn waits_for_link_round_trips_and_self_links_are_refused() {
    let Some(store) = PgStore::fresh_test_db().await else {
        eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
        return;
    };
    let applied = store
        .apply(
            ChangeSet {
                run: RunKind::Filing,
                capture: None,
                ops: vec![
                    create(ItemKind::Task, "Finish the monitoring move", &[]),
                    create(ItemKind::Note, "Mini PC", &[]),
                ],
                role: None,
                model: None,
            },
            ts("2026-12-08T10:00:00Z"),
        )
        .await
        .unwrap();
    let task = applied.created(0).unwrap();
    let note = applied.created(1).unwrap();

    store
        .apply(
            ChangeSet {
                run: RunKind::Filing,
                capture: None,
                ops: vec![ChangeOp::Link {
                    from: ItemRef::Existing(task),
                    to: ItemRef::Existing(note),
                    relation: Relation::WaitsFor,
                    reason: "the task waits for the mini PC".into(),
                }],
                role: None,
                model: None,
            },
            ts("2026-12-08T11:00:00Z"),
        )
        .await
        .unwrap();

    let from = store.links(task).await.unwrap();
    let to = store.links(note).await.unwrap();
    let expected = |link: &letopis_core::ports::LinkInfo| {
        link.relation == Relation::WaitsFor && link.from == task && link.to == note
    };
    assert!(
        from.iter().any(expected),
        "the source sees the link: {from:?}"
    );
    assert!(to.iter().any(expected), "the target sees the link: {to:?}");

    let err = store
        .apply(
            ChangeSet {
                run: RunKind::Filing,
                capture: None,
                ops: vec![ChangeOp::Link {
                    from: ItemRef::Existing(task),
                    to: ItemRef::Existing(task),
                    relation: Relation::WaitsFor,
                    reason: "itself".into(),
                }],
                role: None,
                model: None,
            },
            ts("2026-12-08T12:00:00Z"),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, letopis_core::error::StoreError::Invalid(_)),
        "a self-link is refused as invalid input, not a database error: {err:?}"
    );
}
