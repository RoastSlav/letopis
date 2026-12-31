//! The mentions step: parse, fallback on failure, sensitivity passed through.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use letopis_core::error::ModelError;
use letopis_core::item::Sensitivity;
use letopis_core::model::Role;
use letopis_engine::mentions::{extract, parse_mentions};
use serde_json::json;

#[test]
fn parse_keeps_texts_and_caps_at_eight() {
    let reply = r#"{"mentions":[
        {"text":"mini pc"},{"text":"proxmox"},{"text":"Ivan"},
        {"text":"flux"},{"text":"tips"},{"text":"one"},{"text":"two"},
        {"text":"three"},{"text":"nine"}
    ]}"#;
    let got = parse_mentions(reply).unwrap();
    assert_eq!(got.len(), 8);
    assert_eq!(got[0], "mini pc");
    assert_eq!(got[7], "three");
}

#[test]
fn parse_trims_dedupes_and_skips_empty() {
    let reply = r#"{"mentions":[{"text":" Mini PC "},{"text":"mini pc"},{"text":""},{"text":"  "},{"text":"Proxmox"}]}"#;
    let got = parse_mentions(reply).unwrap();
    assert_eq!(got, vec!["Mini PC", "Proxmox"]);
}

#[test]
fn parse_rejects_bad_json() {
    let err = parse_mentions("not json").unwrap_err();
    assert!(err.to_string().contains("not valid"));
}

#[tokio::test]
async fn extract_reads_mentions_from_model() {
    let tb = Testbed::new();
    tb.models
        .answer_json(Role::Mentions, json!({"mentions":[{"text":"the mini pc"}]}));
    let got = extract(
        &tb.deps(),
        "installed proxmox on the mini pc",
        Sensitivity::Normal,
    )
    .await;
    assert_eq!(got, vec!["the mini pc"]);
}

#[tokio::test]
async fn extract_falls_back_to_empty_on_failure() {
    let tb = Testbed::new();
    tb.models.fail(
        Role::Mentions,
        ModelError::Unavailable {
            tried: vec!["down".into()],
            retry_at: None,
            backed_off: true,
        },
    );
    let got = extract(
        &tb.deps(),
        "installed proxmox on the mini pc",
        Sensitivity::Normal,
    )
    .await;
    assert!(got.is_empty());
}

#[tokio::test]
async fn extract_passes_sensitivity_through() {
    let tb = Testbed::new();
    tb.models
        .answer_json(Role::Mentions, json!({"mentions":[]}));
    let _ = extract(&tb.deps(), "secret", Sensitivity::Sensitive).await;
    let reqs = tb.models.requests_for(Role::Mentions);
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].sensitivity, Sensitivity::Sensitive);
    assert!(reqs[0].json);
}

/// With a stored "Mini PC for the management server" and the message
/// "installed proxmox on the mini pc", the MENTIONS block lists that item for «the mini pc».
#[tokio::test]
async fn mentions_block_lists_matching_item_for_mention() {
    let tb = Testbed::new();
    // Stored item the mention should resolve to.
    tb.seed(
        letopis_core::item::ItemKind::Thing,
        "Mini PC for the management server",
    )
    .await;

    // Mentions step answer.
    tb.models
        .answer_json(Role::Mentions, json!({"mentions":[{"text":"the mini pc"}]}));
    // The filing itself (no changes).
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture",
            "question": null,
            "items": [],
            "people": [],
            "projects": [],
            "self": {"name": null, "facts": []},
            "updates": [],
            "verdicts": [],
            "met": [],
            "preferences": [],
            "word_fixes": []
        }),
    );

    let _ = tb.file("installed proxmox on the mini pc").await;

    let mention_reqs = tb.models.requests_for(Role::Mentions);
    assert_eq!(mention_reqs.len(), 1, "one mentions call");
    let reqs = tb.models.requests_for(Role::QuickPass);
    assert!(!reqs.is_empty(), "quick pass was called");
    let filing_prompt = &reqs[0].user;
    let line = filing_prompt
        .lines()
        .find(|l| l.starts_with("«the mini pc» → ["))
        .unwrap_or_else(|| panic!("mention line missing: {filing_prompt}"));
    let rest = line.strip_prefix("«the mini pc» → [").unwrap();
    let (num, tail) = rest.split_once("] ").unwrap();
    assert!(num.parse::<usize>().is_ok(), "bad number: {line}");
    assert_eq!(
        tail, "Mini PC for the management server (thing, owned)",
        "whole mentions line: {line}"
    );
}

/// When no mentions answer is queued, the step falls back and filing still works.
#[tokio::test]
async fn no_mentions_answer_still_files_the_capture() {
    let tb = Testbed::new();
    // No Mentions answer queued - the step falls back. Only the filing answer is queued.
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture",
            "question": null,
            "items": [],
            "people": [],
            "projects": [],
            "self": {"name": null, "facts": []},
            "updates": [],
            "verdicts": [],
            "met": [],
            "preferences": [],
            "word_fixes": []
        }),
    );
    let _ = tb.file("hello").await;

    let mention_reqs = tb.models.requests_for(Role::Mentions);
    assert_eq!(mention_reqs.len(), 1, "mentions was attempted");
    let qp = tb.models.requests_for(Role::QuickPass);
    assert_eq!(qp.len(), 1, "filing is the only QuickPass request");
}

/// Removed items are never shown; closed (non-removed) items are shown with status.
#[tokio::test]
async fn removed_items_are_dropped_but_closed_items_show_status() {
    use letopis_core::change::{ChangeOp, ChangeSet, ItemPatch, RunKind};
    use letopis_core::item::ItemStatus;
    use letopis_core::ports::{Clock, KnowledgeWrite};

    let tb = Testbed::new();
    let removed = tb
        .seed(letopis_core::item::ItemKind::Thing, "Mini PC")
        .await;
    tb.store
        .apply(
            ChangeSet {
                run: RunKind::Filing,
                capture: None,
                ops: vec![ChangeOp::Remove {
                    id: removed,
                    reason: "dup".into(),
                }],
                role: None,
                model: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();

    tb.seed(
        letopis_core::item::ItemKind::Thing,
        "Mini PC for the management server",
    )
    .await;

    let sold = tb
        .seed(letopis_core::item::ItemKind::Thing, "Old Mini PC")
        .await;
    tb.store
        .apply(
            ChangeSet {
                run: RunKind::Filing,
                capture: None,
                ops: vec![ChangeOp::Update {
                    id: sold,
                    patch: ItemPatch {
                        status: Some(ItemStatus::Sold),
                        ..ItemPatch::default()
                    },
                    reason: "sold".into(),
                }],
                role: None,
                model: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();

    tb.models
        .answer_json(Role::Mentions, json!({"mentions":[{"text":"mini pc"}]}));
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent":"capture","question":null,"items":[],"people":[],"projects":[],
            "self":{"name":null,"facts":[]},"updates":[],"verdicts":[],"met":[],
            "preferences":[],"word_fixes":[]
        }),
    );
    let _ = tb.file("installed proxmox on the mini pc").await;
    let filing_prompt = &tb.models.requests_for(Role::QuickPass)[0].user;

    // removed one must not appear
    assert!(
        !filing_prompt
            .lines()
            .any(|l| l.starts_with("«mini pc»") && l.contains("] Mini PC (")),
        "removed item shown: {filing_prompt}"
    );
    // live one shown
    assert!(
        filing_prompt.contains("Mini PC for the management server (thing, owned)"),
        "live missing: {filing_prompt}"
    );
    // sold (closed, not removed) shown with its status
    assert!(
        filing_prompt.contains("Old Mini PC (thing, sold)"),
        "sold status missing: {filing_prompt}"
    );
}
