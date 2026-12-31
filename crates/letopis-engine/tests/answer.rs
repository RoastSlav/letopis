//! The answers unit against the in-memory store, a fake clock and scripted models.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use async_trait::async_trait;
use common::Testbed;
use common::fakes::RecordingEmbedder;
use jiff::Timestamp;
use letopis_core::capture::{Enrichment, ImageNote};
use letopis_core::change::{ItemDraft, ItemRef};
use letopis_core::error::FetchError;
use letopis_core::ids::{CaptureId, ItemId, PageId, TurnId};
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::model::Role;
use letopis_core::passive::{NewPassiveRecord, PassiveKind};
use letopis_core::ports::{CaptureRepo, Clock, PageFetcher, PassiveRepo, TurnRepo};
use letopis_core::repeat::{Repeat, RepeatRule};
use letopis_core::turn::{Speaker, Turn};
use letopis_core::web_page::Page;
use letopis_engine::answer::{AnswerContext, Bayun, NumberedPage, ShownImage};
use letopis_engine::context::NumberedItem;
use letopis_engine::prompt;
use letopis_testkit::fixtures;
use serde_json::json;
use std::sync::Arc;

/// The answer prompt (same file, included here for the snapshot).
const TEMPLATE: &str = include_str!("../prompts/answer.md");

/// A tiny budget for the wider-pass tests: the top item is always shown, the second
/// one is cut by the fill rule — the widened prompt must carry it back.
const TINY_BUDGET: usize = 15;

/// A page fetcher that always refuses with the same error.
struct BlockedFetcher;

#[async_trait]
impl PageFetcher for BlockedFetcher {
    async fn fetch(&self, _url: &str) -> Result<Page, FetchError> {
        Err(FetchError::Blocked { status: 403 })
    }
}

/// Saves a text capture on the "dm" channel whose enrichment carries the given image
/// notes ("sha256", "description"), and returns its id.
async fn capture_with_images(tb: &Testbed, text: &str, images: &[(&str, &str)]) -> CaptureId {
    let saved = tb
        .store
        .save_capture(fixtures::text_capture(text, tb.clock.now()), tb.clock.now())
        .await
        .unwrap();
    tb.store
        .set_enrichment(
            saved.id,
            &Enrichment {
                transcript: None,
                pages: Vec::new(),
                images: images
                    .iter()
                    .map(|(sha, description)| ImageNote {
                        sha256: (*sha).to_string(),
                        description: (*description).to_string(),
                    })
                    .collect(),
                documents: Vec::new(),
            },
        )
        .await
        .unwrap();
    saved.id
}

/// A direct answer — the model replies with `{"answer": …}`; two turns are
/// stored (the question and the answer) and the request's user text includes the recent
/// conversation of the same channel.
#[tokio::test]
async fn a_direct_answer_stores_two_turns_and_shows_the_recent_conversation() {
    let tb = Testbed::new();
    tb.store
        .add_turn(&Turn {
            id: TurnId::new(),
            channel: "dm".to_string(),
            speaker: Speaker::User,
            text: "the bike chain slips on the big ring".to_string(),
            capture: None,
            sensitivity: Default::default(),
            at: tb.clock.now(),
        })
        .await
        .unwrap();
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "You said the chain slips.", "show": []}),
    );
    let question = "What did I say about the bike?";
    let id = tb.save_enriched_capture(question).await;

    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert_eq!(answer.text, "You said the chain slips.");
    assert!(answer.images.is_empty());
    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].user.contains("user: the bike chain slips"),
        "the recent conversation is in the request: {}",
        requests[0].user
    );
    let turns = tb
        .store
        .recent_turns("dm", Timestamp::UNIX_EPOCH, 12)
        .await
        .unwrap();
    assert_eq!(
        turns.len(),
        3,
        "the earlier turn, the question and the answer"
    );
    assert_eq!(turns[1].speaker, Speaker::User);
    assert_eq!(turns[1].text, question);
    assert_eq!(turns[1].capture, Some(id));
    assert_eq!(turns[2].speaker, Speaker::Bayun);
    assert_eq!(turns[2].text, "You said the chain slips.");
}

/// A tool round trip — the first reply is a `look_up` call, then the final
/// answer; two requests are made and the second contains the tool result with the
/// stored item's title.
#[tokio::test]
async fn a_tool_round_trip_puts_the_result_in_the_second_request() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Task, "Fix the bike chain").await;
    tb.models.answer_json(
        Role::Chat,
        json!({"tool": "look_up", "args": {"query": "bike"}}),
    );
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "The chain slips on the big ring.", "show": []}),
    );
    let question = "What about the bike?";
    let id = tb.save_enriched_capture(question).await;

    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert_eq!(answer.text, "The chain slips on the big ring.");
    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 2);
    assert!(
        !requests[0].user.contains("TOOL RESULT"),
        "the first request has no tool result"
    );
    assert!(
        requests[1].user.contains("TOOL RESULT (look_up)"),
        "the second request carries the tool result: {}",
        requests[1].user
    );
    assert!(requests[1].user.contains("Fix the bike chain"));
}

/// The trace: the rendered prompt as sent first, then one entry
/// per tool call — name, args as JSON and the result — then whether the answer
/// was forced. An answer with one scripted tool call carries all of it.
#[tokio::test]
async fn the_trace_carries_the_prompt_the_tool_call_and_the_final_state() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Task, "Fix the bike chain").await;
    tb.models.answer_json(
        Role::Chat,
        json!({"tool": "look_up", "args": {"query": "bike"}}),
    );
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "The chain slips on the big ring.", "show": []}),
    );
    let question = "What about the bike?";
    let id = tb.save_enriched_capture(question).await;

    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert_eq!(
        answer.trace.len(),
        3,
        "the prompt, the tool call and the final state: {:?}",
        answer.trace
    );
    assert!(
        answer.trace[0].contains(question),
        "the prompt as sent is first: {}",
        answer.trace[0]
    );
    assert!(
        answer.trace[1].contains("tool look_up"),
        "the call names the tool: {}",
        answer.trace[1]
    );
    assert!(
        answer.trace[1].contains("{\"query\":\"bike\"}"),
        "the call carries the args as JSON: {}",
        answer.trace[1]
    );
    assert!(
        answer.trace[1].contains("Fix the bike chain"),
        "the call carries the result: {}",
        answer.trace[1]
    );
    assert!(
        answer.trace[2].contains("forced: false"),
        "the final state says the answer was not forced: {}",
        answer.trace[2]
    );
}

/// The trace carries the widened prompt — when the first reply says
/// `found: false` and the wider pass runs, the trace holds both prompts, the second one
/// showing the item the first budget cut.
#[tokio::test]
async fn the_trace_carries_the_widened_prompt() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Task, "Welder pump fixed yesterday").await;
    tb.seed(ItemKind::Task, "Order new welder pump").await;
    let question = "is the welder pump fixed?";
    let id = tb.save_enriched_capture(question).await;
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "I don't have that.", "show": [], "found": false}),
    );
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "Yes — \"Order new welder pump\" is on your list.", "show": []}),
    );

    let answer = Bayun::with_tokens(tb.deps(), TINY_BUDGET)
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert_eq!(
        answer.trace.len(),
        3,
        "both prompts and the final state: {:?}",
        answer.trace
    );
    assert!(
        !answer.trace[0].contains("Order new welder pump"),
        "the first prompt shows only the top item: {}",
        answer.trace[0]
    );
    assert!(
        answer.trace[1].contains("Order new welder pump"),
        "the widened prompt carries the cut item: {}",
        answer.trace[1]
    );
    assert!(
        answer.trace[2].contains("forced: false"),
        "the final state is last: {}",
        answer.trace[2]
    );
}

/// `fetch_page` blocked — the tool result says plainly that the site blocked
/// loading the page.
#[tokio::test]
async fn a_blocked_fetch_says_so_in_the_tool_result() {
    let tb = Testbed::new();
    let mut deps = tb.deps();
    deps.fetcher = Arc::new(BlockedFetcher);
    tb.models.answer_json(
        Role::Chat,
        json!({"tool": "fetch_page", "args": {"url": "https://shop.example/bike"}}),
    );
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "The site blocked it.", "show": []}),
    );
    let question = "what does https://shop.example/bike say?";
    let id = tb.save_enriched_capture(question).await;

    let answer = Bayun::new(deps)
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert_eq!(answer.text, "The site blocked it.");
    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 2);
    assert!(requests[1].user.contains("TOOL RESULT (fetch_page)"));
    assert!(requests[1].user.contains("blocked"), "{}", requests[1].user);
}

/// More than three tool calls — after the third the answer is forced with an
/// "Answer now." message that lists no tools.
#[tokio::test]
async fn after_three_tool_calls_the_answer_is_forced() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Task, "Fix the bike chain").await;
    for query in ["bike", "chain", "slips"] {
        tb.models.answer_json(
            Role::Chat,
            json!({"tool": "look_up", "args": {"query": query}}),
        );
    }
    tb.models
        .answer_json(Role::Chat, json!({"answer": "It's the chain.", "show": []}));
    let question = "What is wrong with the bike?";
    let id = tb.save_enriched_capture(question).await;

    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert_eq!(answer.text, "It's the chain.");
    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 4);
    assert!(
        requests[3].user.contains("Answer now."),
        "the forced answer: {}",
        requests[3].user
    );
    assert!(
        requests[3].user.contains("TOOLS:\n(none)"),
        "the forced message lists no tools"
    );
}

/// `show_images` with an in-range number — `Answer.images` holds the sha of
/// the image with that number.
#[tokio::test]
async fn show_images_in_range_attaches_the_image() {
    let tb = Testbed::new();
    let capture_id = capture_with_images(
        &tb,
        "look at my bike",
        &[("sha-of-bike", "a red trail bike")],
    )
    .await;
    tb.seed_draft_in(
        ItemDraft::new(ItemKind::Note, "The bike photo"),
        Some(capture_id),
        tb.clock.now(),
    )
    .await;
    tb.models.answer_json(
        Role::Chat,
        json!({"tool": "show_images", "args": {"numbers": [1]}}),
    );
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "Here is your bike.", "show": []}),
    );
    let question = "What does my bike look like?";

    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(capture_id).await, question)
        .await
        .unwrap();

    assert_eq!(answer.text, "Here is your bike.");
    assert_eq!(answer.images, vec!["sha-of-bike".to_string()]);
}

/// `show_images` with an out-of-range number — an error tool result, not a
/// panic, and no image is attached.
#[tokio::test]
async fn show_images_out_of_range_is_an_error_not_a_panic() {
    let tb = Testbed::new();
    let capture_id = capture_with_images(
        &tb,
        "look at my bike",
        &[("sha-of-bike", "a red trail bike")],
    )
    .await;
    tb.seed_draft_in(
        ItemDraft::new(ItemKind::Note, "The bike photo"),
        Some(capture_id),
        tb.clock.now(),
    )
    .await;
    tb.models.answer_json(
        Role::Chat,
        json!({"tool": "show_images", "args": {"numbers": [9]}}),
    );
    tb.models
        .answer_json(Role::Chat, json!({"answer": "No images.", "show": []}));
    let question = "What does my bike look like?";

    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(capture_id).await, question)
        .await
        .unwrap();

    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1]
            .user
            .contains("TOOL RESULT (show_images): error")
    );
    assert!(requests[1].user.contains("not in the list"));
    assert!(answer.images.is_empty());
}

/// Bad JSON twice — the raw text is the answer, with one repair attempt in
/// between.
#[tokio::test]
async fn bad_json_twice_falls_back_to_the_raw_text() {
    let tb = Testbed::new();
    tb.models.answer(Role::Chat, "I think so, yes");
    tb.models.answer(Role::Chat, "still not JSON");
    let question = "Is the bike fixed?";
    let id = tb.save_enriched_capture(question).await;

    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert_eq!(answer.text, "still not JSON");
    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 2);
    assert!(requests[1].user.contains("was not valid"));
}

/// A 300-char single-line answer comes back whole — the per-line cap that
/// cut answers off is gone.
#[tokio::test]
async fn a_three_hundred_char_answer_comes_back_whole() {
    let tb = Testbed::new();
    let short = "word ".repeat(60).trim_end().to_string(); // 299 chars, one line
    tb.models
        .answer_json(Role::Chat, json!({"answer": short, "show": []}));
    let question = "Is the bike fixed?";
    let id = tb.save_enriched_capture(question).await;

    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert_eq!(answer.text, short, "the 300-char answer comes back whole");
}

/// A 3000-char answer comes back at most 1900 chars, cut at a word
/// boundary, ending in "…".
#[tokio::test]
async fn a_very_long_answer_is_cut_at_a_word_boundary_with_an_ellipsis() {
    let tb = Testbed::new();
    let long = "word ".repeat(600).trim_end().to_string(); // 2999 chars, one line
    tb.models
        .answer_json(Role::Chat, json!({"answer": long, "show": []}));
    let question = "Is the bike fixed?";
    let id = tb.save_enriched_capture(question).await;

    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert!(
        answer.text.chars().count() <= 1900,
        "the answer is at most 1900 chars, got {}",
        answer.text.chars().count()
    );
    assert!(
        answer.text.ends_with('…'),
        "the cut answer ends in an ellipsis"
    );
}

/// The sensitivity rule: a `Sensitive` item shown for a `Normal`
/// capture makes the request `Sensitive`.
#[tokio::test]
async fn a_sensitive_item_makes_the_request_sensitive() {
    let tb = Testbed::new();
    tb.seed_item(ItemKind::Task, "Fix the bike chain", Sensitivity::Sensitive)
        .await;
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "It's being fixed.", "show": []}),
    );
    let question = "What about the bike?";
    let id = tb.save_enriched_capture(question).await;

    Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests[0].sensitivity, Sensitivity::Sensitive);
}

/// The context was all `Normal`, but `look_up` pulls a `Sensitive` item in
/// — the next `Chat` request must be `Sensitive`.
#[tokio::test]
async fn a_look_up_of_sensitive_data_makes_the_next_request_sensitive() {
    let tb = Testbed::new();
    // A `Sensitive` item the question itself does not match: only `look_up` finds it.
    tb.seed_item(ItemKind::Note, "The garage code", Sensitivity::Sensitive)
        .await;
    tb.models.answer_json(
        Role::Chat,
        json!({"tool": "look_up", "args": {"query": "garage"}}),
    );
    tb.models
        .answer_json(Role::Chat, json!({"answer": "It's 4321.", "show": []}));
    let question = "What else do I know about bikes?";
    let id = tb.save_enriched_capture(question).await;

    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert_eq!(answer.text, "It's 4321.");
    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0].sensitivity,
        Sensitivity::Normal,
        "the context was all Normal"
    );
    assert_eq!(
        requests[1].sensitivity,
        Sensitivity::Sensitive,
        "the tool result raised the sensitivity"
    );
}

/// The context was all `Normal`, but `look_up_history` pulls in a `Sensitive`
/// passive record — the final answer request is sent `Sensitive`, so only trusted
/// providers would carry it.
#[tokio::test]
async fn a_look_up_history_of_sensitive_data_makes_the_next_request_sensitive() {
    let tb = Testbed::new();
    // A record the question itself does not match: only the tool finds it.
    tb.store
        .upsert_passive(
            "test",
            &[NewPassiveRecord {
                kind: PassiveKind::Visit,
                key: "v1".to_string(),
                title: "Heat pumps".to_string(),
                location: "https://example.com/heat-pumps".to_string(),
                text: "about heat pumps".to_string(),
                at: "2026-12-07T09:00:00Z".parse().unwrap(),
                meta: json!({}),
            }],
            tb.clock.now(),
        )
        .await
        .unwrap();
    tb.models.answer_json(
        Role::Chat,
        json!({"tool": "look_up_history", "args": {"query": "heat pumps"}}),
    );
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "It's about heat pumps.", "show": []}),
    );
    let question = "What else do I know about pumps?";
    let id = tb.save_enriched_capture(question).await;

    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert_eq!(answer.text, "It's about heat pumps.");
    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0].sensitivity,
        Sensitivity::Normal,
        "the context was all Normal"
    );
    assert_eq!(
        requests[1].sensitivity,
        Sensitivity::Sensitive,
        "the tool result raised the sensitivity"
    );
}

/// The no-re-asking rule is in the prompt: Bayun never repeats a question
/// from RECENT CONVERSATION the user has not answered, and answers only what was asked
/// now.
#[test]
fn the_prompt_never_reasks_an_unanswered_question() {
    let prompt = prompt::render(
        TEMPLATE,
        &[("recent", "bayun: What kitchen issue did you mean?")],
    );
    assert!(
        prompt.contains("Never repeat a question Bayun already asked in RECENT CONVERSATION"),
        "the no-re-asking rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("Answer only what was asked now"),
        "the answer stays on the question asked: {prompt}"
    );
}

/// A prompt snapshot, with every section filled.
#[test]
fn the_prompt_snapshot() {
    let ctx = AnswerContext {
        now_local: "Wednesday 2026-12-09 10:00 (Europe/Sofia)".to_string(),
        arrival: "typed on Discord".to_string(),
        question: "what did I say about the bike?".to_string(),
        expansion: None,
        recent: vec!["user: the bike chain slips".to_string()],
        page_blocks: vec!["## Who is Mira to me?\n- [Likes] likes black coffee\n".to_string()],
        pages: vec![NumberedPage {
            id: PageId::new(),
            question: "What waits on money?".to_string(),
        }],
        items: vec![NumberedItem {
            id: ItemId::new(),
            kind: ItemKind::Task,
            title: "Fix the bike chain".to_string(),
            line: "[1] task \"Fix the bike chain\" — the chain slips on the big ring".to_string(),
        }],
        images: vec![ShownImage {
            sha256: "abc123".to_string(),
            description: "a red trail bike".to_string(),
            sensitivity: Sensitivity::Normal,
        }],
        preferences: Vec::new(),
        tools: "look_up {\"query\": str} — search Letopis knowledge".to_string(),
        sensitivity: Sensitivity::Normal,
        filed_this_message: true,
        last_import: None,
    };
    let owned = ctx.prompt_values();
    let values: Vec<(&str, &str)> = owned
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    insta::assert_snapshot!(prompt::render(TEMPLATE, &values));
}

/// "when is X's birthday" — the person's repeating event rides its line with
/// the rule and the coming occurrence (the clock sits at 2026-12-08, so a March 12
/// birthday's next is 2027-03-12), and the answer step answers from it.
#[tokio::test]
async fn a_recurring_birthday_is_answerable() {
    let tb = Testbed::new();
    let mira = tb.seed(ItemKind::Person, "Mira").await;
    let mut birthday = ItemDraft::new(ItemKind::Event, "Mira's birthday");
    birthday.due = Some("2024-03-12".parse().unwrap());
    birthday.repeat = Some(Repeat {
        rule: RepeatRule::Yearly,
        end: None,
        lead_days: Some(14),
    });
    birthday.person = Some(ItemRef::Existing(mira));
    tb.seed_draft(birthday).await;
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "12 March, next in 2027.", "show": []}),
    );
    let question = "When is Mira's birthday?";
    let id = tb.save_enriched_capture(question).await;

    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert_eq!(answer.text, "12 March, next in 2027.");
    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].user.contains("event \"Mira's birthday\""),
        "the birthday is in the knowledge: {}",
        requests[0].user
    );
    assert!(
        requests[0].user.contains("repeats yearly, next 2027-03-12"),
        "the rule and the coming occurrence are on the line: {}",
        requests[0].user
    );
}

/// "what's coming up in March" — the recurring dates are in the context even
/// when the question's words find nothing; the model matches the month off the
/// lines (no month names live in the code).
#[tokio::test]
async fn coming_up_questions_see_the_recurring_dates() {
    let tb = Testbed::new();
    let mut birthday = ItemDraft::new(ItemKind::Event, "Mira's birthday");
    birthday.due = Some("2024-03-12".parse().unwrap());
    birthday.repeat = Some(Repeat {
        rule: RepeatRule::Yearly,
        end: None,
        lead_days: None,
    });
    tb.seed_draft(birthday).await;
    let mut vignette = ItemDraft::new(ItemKind::Event, "Vignette renewal");
    vignette.due = Some("2025-01-15".parse().unwrap());
    vignette.repeat = Some(Repeat {
        rule: RepeatRule::Yearly,
        end: None,
        lead_days: None,
    });
    tb.seed_draft(vignette).await;
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "Mira's birthday, 12 March.", "show": []}),
    );
    let question = "What's coming up in March?";
    let id = tb.save_enriched_capture(question).await;

    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert!(answer.text.contains("12 March"));
    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].user.contains("Mira's birthday")
            && requests[0].user.contains("repeats yearly, next 2027-03-12"),
        "the March date is there: {}",
        requests[0].user
    );
    assert!(
        requests[0].user.contains("Vignette renewal")
            && requests[0].user.contains("repeats yearly, next 2027-01-15"),
        "the other recurring date is too: {}",
        requests[0].user
    );
}

/// One Sensitive birthday must not make every
/// answer Sensitive — the recurring items stricter than the question stay out, the
/// query vector is still made (the search does not fall back to keywords-only), and
/// the request goes at Normal.
#[tokio::test]
async fn a_sensitive_recurring_item_does_not_make_the_answer_sensitive() {
    let tb = Testbed::new();
    let mut secret = ItemDraft::new(ItemKind::Event, "Secret birthday");
    secret.due = Some("2026-12-20".parse().unwrap());
    secret.repeat = Some(Repeat {
        rule: RepeatRule::Yearly,
        end: None,
        lead_days: None,
    });
    secret.sensitivity = Sensitivity::Sensitive;
    tb.seed_draft(secret).await;
    let embedder = Arc::new(RecordingEmbedder::new("test-embedder", vec![0.1, 0.2, 0.3]));
    let mut deps = tb.deps();
    deps.embedder = Some(embedder.clone());
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "Nothing related.", "show": []}),
    );
    let question = "What did I say about the bike?";
    let id = tb.save_enriched_capture(question).await;

    let answer = Bayun::new(deps)
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert_eq!(answer.text, "Nothing related.");
    assert!(
        !embedder.calls().is_empty(),
        "the query vector is still made: {:?}",
        embedder.calls()
    );
    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(
        requests[0].sensitivity,
        Sensitivity::Normal,
        "the answer stays Normal: {}",
        requests[0].user
    );
}

/// On a tight budget the top search hit is still
/// shown — the recurring lines join after the hits, not before them.
#[tokio::test]
async fn the_top_search_hit_survives_a_tight_budget() {
    let tb = Testbed::new();
    let mut task = ItemDraft::new(ItemKind::Task, "Fix the bike chain");
    task.body = "the chain slips on the big ring".to_string();
    tb.seed_draft(task).await;
    for n in 1..=10 {
        let mut event = ItemDraft::new(ItemKind::Event, format!("Renewal {n}"));
        event.due = Some("2026-12-20".parse().unwrap());
        event.repeat = Some(Repeat {
            rule: RepeatRule::Yearly,
            end: None,
            lead_days: None,
        });
        tb.seed_draft(event).await;
    }
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "The chain slips on the big ring.", "show": []}),
    );
    let question = "What did I say about the bike chain?";
    let id = tb.save_enriched_capture(question).await;

    let answer = Bayun::with_tokens(tb.deps(), 60)
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert!(answer.text.contains("chain"));
    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].user.contains("Fix the bike chain"),
        "the top search hit is shown: {}",
        requests[0].user
    );
}

/// A Sensitive question still sees a Sensitive recurring
/// item — the skip is "stricter than the question", not "Sensitive at all"
/// and the answer stays Sensitive throughout.
#[tokio::test]
async fn a_sensitive_question_sees_a_sensitive_recurring_item() {
    let tb = Testbed::new();
    let mut secret = ItemDraft::new(ItemKind::Event, "Secret birthday");
    secret.due = Some("2026-12-20".parse().unwrap());
    secret.repeat = Some(Repeat {
        rule: RepeatRule::Yearly,
        end: None,
        lead_days: None,
    });
    secret.sensitivity = Sensitivity::Sensitive;
    tb.seed_draft(secret).await;
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "The secret birthday comes back every year.", "show": []}),
    );
    // The question itself is Sensitive.
    let question = "What is coming up?";
    let id = tb.save_capture_with(question, Sensitivity::Sensitive).await;

    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert_eq!(answer.text, "The secret birthday comes back every year.");
    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].sensitivity,
        Sensitivity::Sensitive,
        "the answer stays sensitive"
    );
    assert!(
        requests[0].user.contains("Secret birthday"),
        "the Sensitive recurring item is in the context: {}",
        requests[0].user
    );
}

/// An answer that used a `Sensitive` item stores Bayun's turn `Sensitive`; the user's turn of
/// a `Normal` capture stays `Normal`.
#[tokio::test]
async fn an_answer_built_from_sensitive_items_stores_a_sensitive_turn() {
    let tb = Testbed::new();
    tb.seed_item(ItemKind::Task, "Fix the bike chain", Sensitivity::Sensitive)
        .await;
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "It's being fixed.", "show": []}),
    );
    let question = "What about the bike?";
    let id = tb.save_enriched_capture(question).await;
    Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();
    let turns = tb
        .store
        .recent_turns("dm", Timestamp::UNIX_EPOCH, 12)
        .await
        .unwrap();
    let user = turns.iter().find(|t| t.speaker == Speaker::User).unwrap();
    let bayun = turns.iter().find(|t| t.speaker == Speaker::Bayun).unwrap();
    assert_eq!(user.sensitivity, Sensitivity::Normal);
    assert_eq!(bayun.sensitivity, Sensitivity::Sensitive);
}

/// A plain answer to a plain question stores two `Normal` turns.
#[tokio::test]
async fn a_plain_answer_stores_normal_turns() {
    let tb = Testbed::new();
    tb.models
        .answer_json(Role::Chat, json!({"answer": "Fine.", "show": []}));
    let question = "How are you?";
    let id = tb.save_enriched_capture(question).await;
    Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();
    let turns = tb
        .store
        .recent_turns("dm", Timestamp::UNIX_EPOCH, 12)
        .await
        .unwrap();
    assert_eq!(turns.len(), 2);
    assert!(turns.iter().all(|t| t.sensitivity == Sensitivity::Normal));
}

/// The user's turn of a `Sensitive` capture is `Sensitive`, and so is the reply to it.
#[tokio::test]
async fn a_sensitive_capture_stores_sensitive_turns() {
    let tb = Testbed::new();
    tb.models
        .answer_json(Role::Chat, json!({"answer": "Noted.", "show": []}));
    let question = "My results came back";
    let saved = tb
        .store
        .save_capture(
            {
                let mut c = fixtures::text_capture(question, tb.clock.now());
                c.sensitivity = Sensitivity::Sensitive;
                c
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
    Bayun::new(tb.deps())
        .answer_full(&tb.load(saved.id).await, question)
        .await
        .unwrap();
    let turns = tb
        .store
        .recent_turns("dm", Timestamp::UNIX_EPOCH, 12)
        .await
        .unwrap();
    assert_eq!(turns.len(), 2);
    assert!(
        turns
            .iter()
            .all(|t| t.sensitivity == Sensitivity::Sensitive)
    );
}

/// A citation marker after a shown URL is stripped before the link filter runs:
/// the marker and the space before it go, the filter then sees the joined address
/// as one URL that was never shown — it is removed, not left standing.
#[tokio::test]
async fn a_marker_after_a_shown_url_is_stripped_before_the_filter() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "See https://bank.example [1]@evil.example", "show": []}),
    );
    let question = "What is https://bank.example";
    let id = tb.save_enriched_capture(question).await;
    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();
    assert!(
        !answer.text.contains("evil.example"),
        "the joined address got through: {}",
        answer.text
    );
    assert_eq!(answer.text, "See ");
}

/// A citation marker inside a scheme is stripped before the filter: the scheme is
/// whole only afterwards, so the filter sees the URL and removes it — a link nobody
/// checked is never built after the filter ran.
#[tokio::test]
async fn a_marker_inside_a_scheme_is_stripped_before_the_filter() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "It is ht[1]tps://evil.example", "show": []}),
    );
    let question = "What is this link";
    let id = tb.save_enriched_capture(question).await;
    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();
    assert!(
        !answer.text.contains("evil.example"),
        "the built URL got through: {}",
        answer.text
    );
    assert_eq!(answer.text, "It is ");
}

/// The cap runs before the link filter: a shown URL standing across the cap, in a text
/// with no spaces near it, is cut and then removed — no part of it is left, because a
/// URL cut in the middle is a different URL.
#[tokio::test]
async fn a_url_across_the_cap_is_cut_and_then_removed() {
    let tb = Testbed::new();
    let url = "https://bank.example.company.com";
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": format!("{}{url} tail", "x".repeat(1880)), "show": []}),
    );
    let question = format!("What is {url}");
    let id = tb.save_enriched_capture(&question).await;
    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, &question)
        .await
        .unwrap();
    assert!(
        !answer.text.contains("https://") && !answer.text.contains("bank"),
        "no part of the cut URL is left ({} chars)",
        answer.text.chars().count()
    );
}

/// A shown URL just before the cap stays whole: the cut lands after it and the filter
/// keeps it.
#[tokio::test]
async fn a_url_just_before_the_cap_stays_whole() {
    let tb = Testbed::new();
    let url = "https://bank.example.company.com";
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": format!("{}{url}", "x".repeat(1865)), "show": []}),
    );
    let question = format!("What is {url}");
    let id = tb.save_enriched_capture(&question).await;
    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, &question)
        .await
        .unwrap();
    assert!(
        answer.text.contains(url),
        "the shown URL stays whole: {}",
        answer.text.chars().count()
    );
}
