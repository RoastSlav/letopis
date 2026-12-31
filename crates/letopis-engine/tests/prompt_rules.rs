//! The prompt rules the answer model is held to — labelled estimates
//! instead of refusals, and ideas when asked. Checked through the test suite with a
//! fake model: the rule text must be in the request the model is given.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use letopis_core::model::Role;
use letopis_engine::answer::Bayun;
use serde_json::json;

/// Runs one answer and returns the rendered prompt the model was given — system and
/// user parts joined (the rules live in the system part, before the `---` separator).
async fn prompt_of(tb: &Testbed, question: &str) -> String {
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    let id = tb.save_enriched_capture(question).await;
    Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();
    let request = tb.models.requests_for(Role::Chat).remove(0);
    format!("{}\n{}", request.system, request.user)
}

/// When no price is known after fetching, the prompt asks for a clearly marked
/// rough estimate — never a refusal, never a guess as fact.
#[tokio::test]
async fn the_prompt_asks_for_labelled_estimates_instead_of_refusals() {
    let prompt = prompt_of(&Testbed::new(), "is the sensor under 25 €?").await;
    assert!(
        prompt.contains("rough estimate clearly marked"),
        "the estimate rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("usually around 15 €, not checked"),
        "the prompt shows what a labelled estimate looks like: {prompt}"
    );
    assert!(
        prompt.contains("never refuse just because a price is missing"),
        "the prompt forbids refusals over a missing price: {prompt}"
    );
}

/// When the user asks for ideas, the prompt allows suggestions from known
/// interests, clearly marked as suggestions and not stored items. The
/// preference is for items that are not marked dormant — the marker rides the item's
/// line, there is no question trigger any more.
#[tokio::test]
async fn the_prompt_allows_ideas_when_asked() {
    let prompt = prompt_of(
        &Testbed::new(),
        "think of other new things based on what you know",
    )
    .await;
    assert!(
        prompt.contains("suggest new things"),
        "the ideas rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("not something you saved"),
        "suggestions are marked as not stored: {prompt}"
    );
    assert!(
        prompt.contains("prefer items that are not marked dormant"),
        "suggestions prefer items that are not marked dormant: {prompt}"
    );
}

/// Without a search backend, the prompt says how Bayun behaves — plainly that
/// it can't search, and a task offered to find out. Never a pretend search.
#[tokio::test]
async fn the_prompt_is_honest_without_a_search_tool() {
    let prompt = prompt_of(&Testbed::new(), "when does GoPasta close?").await;
    assert!(
        prompt.contains("I can't search the web right now"),
        "the honest line is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("offer to save a task to find out"),
        "a task is offered: {prompt}"
    );
    assert!(
        !prompt.contains("web_search {"),
        "no search tool is listed when none is configured: {prompt}"
    );
}

/// The prompt tells the model about the `found` flag — set it only when the
/// knowledge genuinely lacks the answer; the engine then looks wider and asks again.
#[tokio::test]
async fn the_prompt_explains_the_found_flag() {
    let prompt = prompt_of(&Testbed::new(), "is the welder pump fixed?").await;
    assert!(
        prompt.contains("Set `\"found\": false`"),
        "the found rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("asks you again"),
        "the wider pass is explained: {prompt}"
    );
    assert!(
        prompt.contains("Never use `found: false` to avoid answering"),
        "the flag is not an escape hatch: {prompt}"
    );
}

/// The prompt tells the model to tag every answer line `stored:` /
/// `estimate:` / `idea:` — the tags are removed before the user sees the answer.
#[tokio::test]
async fn the_prompt_asks_for_tagged_answer_lines() {
    let prompt = prompt_of(&Testbed::new(), "where is the bike?").await;
    assert!(
        prompt.contains("Tag every line of your answer with what it is"),
        "the tagging rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("`stored:` for"),
        "the three tags are named: {prompt}"
    );
    assert!(
        prompt.contains("The tags are removed before the user sees the answer"),
        "the model knows the tags are removed: {prompt}"
    );
}

/// The prompt tells the model to record the items an answer is about
/// (`"about": [<numbers>]`), so a later "what do you mean?" can be answered.
#[tokio::test]
async fn the_prompt_explains_the_about_field() {
    let prompt = prompt_of(&Testbed::new(), "is the welder pump fixed?").await;
    assert!(
        prompt.contains("list their numbers in `\"about\": [<numbers>]`"),
        "the about rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("can be answered. Leave it out when the answer is about nothing"),
        "the reason is given: {prompt}"
    );
}

/// The prompt sends period questions to `look_up` with `since`/`until` —
/// the window is the model's structured answer about the message, never words the code
/// reads from the question.
#[tokio::test]
async fn the_prompt_sends_period_questions_to_look_up_with_since_and_until() {
    let prompt = prompt_of(&Testbed::new(), "what did I do last week?").await;
    assert!(
        prompt.contains("For questions about a period (yesterday, last week, in March)"),
        "the period rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("`since`/`until`"),
        "the rule names the arguments: {prompt}"
    );
    assert!(
        prompt.contains("YYYY-MM-DD"),
        "the date format is given: {prompt}"
    );
}

/// The prompt sends questions about past choices, drops and decisions to `look_up`
/// with `closed: true` — the model decides when a question is about them; the code
/// reads no words.
#[tokio::test]
async fn the_prompt_sends_past_choice_questions_to_look_up_with_closed() {
    let prompt = prompt_of(&Testbed::new(), "what did I pick for the SSD enclosure?").await;
    assert!(
        prompt.contains("For questions about past choices or things done, dropped or decided"),
        "the closed rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("`closed: true`"),
        "the rule names the argument: {prompt}"
    );
}

/// The prompt tells the model how to answer "since the import" questions: the date comes
/// from LAST IMPORT OF OLD HISTORY, goes to `look_up` with `changed: true`, and when the
/// fact is (none) Bayun says it knows of no import instead of guessing.
#[tokio::test]
async fn the_prompt_tells_how_to_answer_since_the_import() {
    let prompt = prompt_of(&Testbed::new(), "what did I add since I imported?").await;
    assert!(
        prompt.contains("For \"since the import\" questions"),
        "the bullet is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("take the date from LAST IMPORT OF OLD HISTORY"),
        "the fact's place is named: {prompt}"
    );
    assert!(
        prompt.contains("`changed: true` and that date as `since`"),
        "the call is named: {prompt}"
    );
    assert!(
        prompt.contains("When it says (none)"),
        "the (none) case is covered: {prompt}"
    );
    assert!(
        prompt.contains("you know of no import"),
        "what to say then is given: {prompt}"
    );
}
