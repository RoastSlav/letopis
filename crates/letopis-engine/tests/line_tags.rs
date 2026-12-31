//! Each answer line says what it is: the model tags its lines
//! `stored:` / `estimate:` / `idea:`; the engine parses the tags out (the stored and
//! shown text is clean) and the typed lines ride along for the adapters that render
//! estimates and ideas differently (the Discord rendering is tested in `letopis-chat`).

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use letopis_core::chat::LineKind;
use letopis_core::model::Role;
use letopis_core::ports::{Clock, TurnRepo};
use letopis_engine::answer::Bayun;
use serde_json::json;

/// A tagged answer becomes typed lines, and the text the turn stores and the answer
/// returns says what each line is without the raw tags: the
/// estimate reads as a guess, the idea keeps its label.
#[tokio::test]
async fn tagged_lines_are_parsed_out_and_the_text_is_clean() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "stored: the bike is in the garage\nestimate: usually around 15 €\nidea: a soldering kit", "show": []}),
    );
    let id = tb
        .save_enriched_capture("where is the bike and what would suit it?")
        .await;

    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, "where is the bike?")
        .await
        .unwrap();

    assert_eq!(
        answer.text,
        "the bike is in the garage\n~usually around 15 € (guess)\nidea: a soldering kit",
        "the text carries no raw tags and says what each line is"
    );
    let kinds: Vec<LineKind> = answer.lines.iter().map(|line| line.kind).collect();
    assert_eq!(
        kinds,
        vec![LineKind::Stored, LineKind::Estimate, LineKind::Idea],
        "the lines are typed"
    );
    assert_eq!(answer.lines[1].text, "usually around 15 €");
    assert_eq!(answer.lines[2].text, "a soldering kit");
    // The stored turn still marks the estimate as a guess — the
    // next turn's RECENT CONVERSATION must not show it as fact.
    let turns = tb
        .store
        .recent_turns("dm", tb.clock.now(), 5)
        .await
        .unwrap();
    assert!(
        turns
            .iter()
            .any(|turn| turn.text.contains("the bike is in the garage")
                && !turn.text.contains("stored:")),
        "the turn carries no raw tags: {turns:?}"
    );
    assert!(
        turns.iter().any(|turn| turn.text.contains("(guess)")),
        "the stored turn marks the guess as a guess: {turns:?}"
    );
}

/// An answer without tags is one stored line per input line: nothing is lost, nothing
/// is invented.
#[tokio::test]
async fn an_untagged_answer_is_plain_stored_lines() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "The bike is in the garage.", "show": []}),
    );
    let id = tb.save_enriched_capture("where is the bike?").await;

    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, "where is the bike?")
        .await
        .unwrap();

    assert_eq!(answer.text, "The bike is in the garage.");
    assert_eq!(answer.lines.len(), 1);
    assert_eq!(answer.lines[0].kind, LineKind::Stored);
    assert_eq!(answer.lines[0].text, "The bike is in the garage.");
}

/// An invented URL is gone from the text AND from the typed lines —
/// Discord renders the lines, so both must pass rule R12's filter (and the cap).
#[tokio::test]
async fn an_unshown_url_is_gone_from_the_text_and_the_lines() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "stored: the bike is in the garage\nstored: see https://invented.example for more", "show": []}),
    );
    let id = tb.save_enriched_capture("where is the bike?").await;

    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, "where is the bike?")
        .await
        .unwrap();

    assert!(
        !answer.text.contains("invented.example"),
        "the invented URL is filtered from the text: {}",
        answer.text
    );
    assert!(
        answer
            .lines
            .iter()
            .all(|line| !line.text.contains("invented.example")),
        "and from the typed lines Discord renders: {:?}",
        answer.lines
    );
    assert!(
        answer.text.contains("the bike is in the garage"),
        "the shown content stays: {}",
        answer.text
    );
}
