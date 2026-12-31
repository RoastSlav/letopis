//! The user's words upgrade an inferred item to extracted, and undo restores it.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use letopis_core::change::{ItemDraft, UndoTarget};
use letopis_core::item::{ItemKind, Provenance};
use letopis_core::model::Role;
use letopis_core::ports::ItemRead;
use letopis_engine::quick_pass::QuickPass;
use letopis_engine::undo::Undoer;
use serde_json::json;

/// A filing update on an inferred item stores `Extracted`; the change log keeps the
/// before-image, so undoing the run puts `Inferred` back.
#[tokio::test]
async fn a_filing_update_upgrades_an_inferred_item_and_undo_restores_it() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Note, "Ivan likes jazz");
    draft.provenance = Provenance::Inferred;
    let id = tb.seed_draft(draft).await;
    tb.models
        .answer_json(Role::Mentions, json!({"mentions": []}));
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [],
            "projects": [], "updates": [{"item": 1, "details": "Ivan likes bebop jazz"}],
            "verdicts": [], "preferences": [], "word_fixes": []
        }),
    );
    let capture = tb.save_enriched_capture("Ivan likes bebop jazz").await;
    let outcome = QuickPass::new(tb.deps()).file(capture).await.unwrap();
    let run = outcome.run.expect("the update applied").run;
    assert_eq!(
        tb.store.item(id).await.unwrap().unwrap().provenance,
        Provenance::Extracted
    );

    Undoer::new(tb.deps())
        .undo(UndoTarget::Run(run))
        .await
        .unwrap();
    assert_eq!(
        tb.store.item(id).await.unwrap().unwrap().provenance,
        Provenance::Inferred,
        "undo restores the before-image"
    );
}
