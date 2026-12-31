//! The recall pipeline against the in-memory
//! store, a fake clock and scripted models — no real model calls (the reranker is a
//! scripted role like any other).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

mod common;

use common::Testbed;
use letopis_core::change::ItemDraft;
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::model::Role;
use letopis_core::ports::{Clock, ItemRead, MentionRepo, Search, SearchQuery};
use letopis_engine::recall;
use letopis_testkit::fixtures::ts;
use serde_json::json;

/// Scores for the rerank fake: one score per document, in document order.
fn scores(values: &[f32]) -> serde_json::Value {
    json!(
        values
            .iter()
            .enumerate()
            .map(|(index, score)| json!({ "index": index, "score": score }))
            .collect::<Vec<_>>()
    )
}

/// 1. A reranker that answers reorders the hits: the store put the title match first,
/// the reranker puts the other item first, and the boosts don't interfere (same age,
/// no focus).
#[tokio::test]
async fn rerank_reorders_the_hits() {
    let tb = Testbed::new();
    let first = tb.seed(ItemKind::Note, "First note").await;
    let second = tb
        .seed_with_body(ItemKind::Note, "Second thing", "a note about it")
        .await;
    tb.models.answer_json(Role::Rerank, scores(&[0.1, 0.9]));

    let hits = recall::search(
        &tb.deps(),
        &SearchQuery {
            text: "note".into(),
            limit: 10,
            ..Default::default()
        },
        Sensitivity::Normal,
    )
    .await
    .unwrap();

    assert_eq!(hits.len(), 2);
    assert_eq!(
        hits[0].item, second,
        "the reranker's top score comes first, got {hits:?}"
    );
    assert_eq!(hits[1].item, first);
    // The rerank call went out with the query and one document per hit.
    let request = &tb.models.requests_for(Role::Rerank)[0];
    assert!(request.user.contains("First note"));
    assert!(request.user.contains("a note about it"));
}

/// 2. At equal relevance a dormant, old item ranks below an awake, fresh one:
///    the recency boost does the holding down, and nothing else moves.
#[tokio::test]
async fn dormant_old_ranks_below_awake_at_equal_relevance() {
    let tb = Testbed::new();
    let mut old_draft = ItemDraft::new(ItemKind::Intention, "Old telescope plan");
    old_draft.dormant = true;
    let old = tb
        .seed_draft_in(old_draft, None, ts("2026-01-01T08:00:00Z"))
        .await;
    let fresh = tb.seed(ItemKind::Intention, "New telescope plan").await;
    // Equal relevance from the reranker: the boosts decide, not the scores.
    tb.models.answer_json(Role::Rerank, scores(&[0.5, 0.5]));

    let plain = tb
        .store
        .search_items(&SearchQuery {
            text: "telescope".into(),
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    // The store order may be either way (ids are random); the pipeline must not be.
    let hits = recall::search(
        &tb.deps(),
        &SearchQuery {
            text: "telescope".into(),
            limit: 10,
            ..Default::default()
        },
        Sensitivity::Normal,
    )
    .await
    .unwrap();

    assert_eq!(hits.len(), plain.len());
    assert_eq!(hits[0].item, fresh, "the awake fresh item ranks first");
    assert_eq!(hits[1].item, old);
}

/// 3. With no reranker configured the search order stands and no boost is applied: the
/// pipeline returns exactly what the store returned — a recency sort on its own is the
/// failure this guards against.
#[tokio::test]
async fn no_reranker_keeps_the_search_order_and_applies_no_boosts() {
    let tb = Testbed::new();
    let mut old_draft = ItemDraft::new(ItemKind::Intention, "Old telescope plan");
    old_draft.dormant = true;
    tb.seed_draft_in(old_draft, None, ts("2026-01-01T08:00:00Z"))
        .await;
    let fresh = tb.seed(ItemKind::Intention, "New telescope plan").await;
    // No Rerank answer scripted: the scripted models fail the role, like a router with
    // no rerank chain.
    let query = SearchQuery {
        text: "telescope".into(),
        limit: 10,
        ..Default::default()
    };
    let plain = tb.store.search_items(&query).await.unwrap();
    let hits = recall::search(&tb.deps(), &query, Sensitivity::Normal)
        .await
        .unwrap();

    assert_eq!(hits, plain, "the search order and scores stand unchanged");
    // The fresh item may still come second in the plain order — the point is that the
    // pipeline changed nothing.
    assert!(hits.iter().any(|hit| hit.item == fresh));
}

/// 4. The rerank request goes at the strictest sensitivity of everything shown (the README's rule): a `Sensitive` item shown for a `Normal` capture makes the call
/// `Sensitive`, so the router keeps it off cloud providers.
#[tokio::test]
async fn the_rerank_request_is_at_the_strictest_sensitivity() {
    let tb = Testbed::new();
    let mut private = ItemDraft::new(ItemKind::Note, "Green server details");
    private.sensitivity = Sensitivity::Sensitive;
    tb.seed_draft_in(private, None, tb.clock.now()).await;
    tb.seed(ItemKind::Note, "Public server notes").await;

    recall::search(
        &tb.deps(),
        &SearchQuery {
            text: "server".into(),
            limit: 10,
            ..Default::default()
        },
        Sensitivity::Normal,
    )
    .await
    .unwrap();

    let requests = tb.models.requests_for(Role::Rerank);
    assert_eq!(requests.len(), 1, "the rerank call was made");
    assert_eq!(
        requests[0].sensitivity,
        Sensitivity::Sensitive,
        "a Sensitive item shown raises the whole call"
    );
}

/// 5. Nonsense scores do not reorder anything: one score too few, and the search order
/// stands (rule R13 — the reply is data, validated before it is used).
#[tokio::test]
async fn bad_scores_leave_the_search_order_alone() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Note, "First note").await;
    tb.seed_with_body(ItemKind::Note, "Second thing", "a note about it")
        .await;
    // One score for two documents: invalid.
    tb.models.answer_json(Role::Rerank, scores(&[0.9]));

    let query = SearchQuery {
        text: "note".into(),
        limit: 10,
        ..Default::default()
    };
    let plain = tb.store.search_items(&query).await.unwrap();
    let hits = recall::search(&tb.deps(), &query, Sensitivity::Normal)
        .await
        .unwrap();
    assert_eq!(hits, plain);
}

/// 6. The evidence boost: a want mentioned four times
/// outranks a one-off at equal relevance — by at most +5%, so it can't outweigh a
/// better match.
#[tokio::test]
async fn evidence_boost_outranks_at_equal_relevance() {
    let tb = Testbed::new();
    let many = tb.seed(ItemKind::Intention, "Compact telescope").await;
    let once = tb.seed(ItemKind::Intention, "Home trainer").await;
    for _ in 0..4 {
        tb.store
            .add_mention(many, None, tb.clock.now())
            .await
            .unwrap();
    }
    tb.store
        .add_mention(once, None, tb.clock.now())
        .await
        .unwrap();
    // Equal relevance from the reranker: the mentions decide.
    tb.models.answer_json(Role::Rerank, scores(&[0.5, 0.5]));

    let hits = recall::search(
        &tb.deps(),
        &SearchQuery {
            text: "telescope trainer".into(),
            limit: 10,
            ..Default::default()
        },
        Sensitivity::Normal,
    )
    .await
    .unwrap();

    assert_eq!(hits.len(), 2);
    assert_eq!(
        hits[0].item, many,
        "four mentions outrank one at equal relevance, got {hits:?}"
    );
    let spread = (hits[0].score - hits[1].score).abs();
    assert!(
        spread < 0.1,
        "the evidence boost is small (±5%), spread {spread}"
    );
}

/// 7. Recency reads the **latest mention**, not creation:
/// an old item mentioned yesterday is fresh, an old untouched item is not.
#[tokio::test]
async fn recency_reads_the_latest_mention_not_creation() {
    let tb = Testbed::new();
    let draft = ItemDraft::new(ItemKind::Intention, "Telescope plan");
    let mentioned = tb
        .seed_draft_in(draft.clone(), None, ts("2026-01-01T08:00:00Z"))
        .await;
    let untouched = tb
        .seed_draft_in(draft, None, ts("2026-01-01T08:00:00Z"))
        .await;
    // One recent mention of the first: its age is now one day, not eleven months.
    tb.store
        .add_mention(mentioned, None, ts("2026-12-07T08:00:00Z"))
        .await
        .unwrap();
    tb.models.answer_json(Role::Rerank, scores(&[0.5, 0.5]));

    let hits = recall::search(
        &tb.deps(),
        &SearchQuery {
            text: "telescope".into(),
            limit: 10,
            ..Default::default()
        },
        Sensitivity::Normal,
    )
    .await
    .unwrap();

    assert_eq!(hits.len(), 2);
    assert_eq!(
        hits[0].item, mentioned,
        "the recently mentioned item is fresh, got {hits:?}"
    );
    assert_eq!(
        hits[1].item, untouched,
        "the untouched old item stays below"
    );
}

/// 8. The evidence boost is capped: ten times the mentions of the cap score the same as
/// the cap — the boost never grows without bound.
#[tokio::test]
async fn the_evidence_boost_is_capped() {
    let tb = Testbed::new();
    let five = tb.seed(ItemKind::Intention, "Five mentions").await;
    let hundred = tb.seed(ItemKind::Intention, "Hundred mentions").await;
    for _ in 0..5 {
        tb.store
            .add_mention(five, None, tb.clock.now())
            .await
            .unwrap();
    }
    for _ in 0..100 {
        tb.store
            .add_mention(hundred, None, tb.clock.now())
            .await
            .unwrap();
    }
    tb.models.answer_json(Role::Rerank, scores(&[0.5, 0.5]));

    let hits = recall::search(
        &tb.deps(),
        &SearchQuery {
            text: "mentions".into(),
            limit: 10,
            ..Default::default()
        },
        Sensitivity::Normal,
    )
    .await
    .unwrap();

    assert_eq!(hits.len(), 2);
    assert!(
        (hits[0].score - hits[1].score).abs() < 1e-6,
        "the cap holds: scores {:?}",
        [hits[0].score, hits[1].score]
    );
}

/// 9. Negative rerank logits are min-max normalised to [0,1] before the boosts:
///    a negative score would sink further under a ×1.1 freshness boost instead of
///    rising, so scores must be non-negative — with scores [-1, -3] the reranker's
///    top stays on top.
#[tokio::test]
async fn negative_rerank_scores_are_normalised_before_the_boosts() {
    let tb = Testbed::new();
    // One old, one fresh: the recency boosts (±10%) are in play either way.
    tb.seed_draft_in(
        ItemDraft::new(ItemKind::Note, "Old note"),
        None,
        ts("2025-06-01T08:00:00Z"),
    )
    .await;
    tb.seed(ItemKind::Note, "Fresh note").await;
    // Negative logits, the reranker's best first: [-1, -3].
    tb.models.answer_json(Role::Rerank, scores(&[-1.0, -3.0]));

    let hits = recall::search(
        &tb.deps(),
        &SearchQuery {
            text: "note".into(),
            limit: 10,
            ..Default::default()
        },
        Sensitivity::Normal,
    )
    .await
    .unwrap();

    assert_eq!(hits.len(), 2);
    // Which item the reranker ranked first: the request's document 0 (the store order
    // is arbitrary, so read it from the call that went out).
    let request = &tb.models.requests_for(Role::Rerank)[0];
    let input: serde_json::Value = serde_json::from_str(&request.user).unwrap();
    let top_document = input["documents"][0].as_str().expect("the documents");
    let top = tb
        .store
        .item(hits[0].item)
        .await
        .unwrap()
        .expect("the item");
    assert!(
        top_document.starts_with(&top.title),
        "the reranker's top (document 0) stays first: got {:?}",
        hits
    );
    for hit in &hits {
        assert!(
            hit.score >= 0.0,
            "the scores are normalised to [0,1] before the boosts, got {:?}",
            hits
        );
    }
}
