//! The answer context against the in-memory store, a fake clock and scripted models:
//! the token budget fills items by size, the items the current
//! capture filed are always in, and one hop from the top hits brings their world.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use jiff::{SignedDuration, Timestamp};
use letopis_core::capture::{DocumentText, Enrichment, ImageNote};
use letopis_core::change::{
    ChangeOp, ChangeSet, ItemDraft, ItemRef, Relation, RunKind, UndoTarget,
};
use letopis_core::error::StoreError;
use letopis_core::ids::{CaptureId, ItemId, RunId};
use letopis_core::item::{ItemKind, ItemStatus, Sensitivity};
use letopis_core::model::Role;
use letopis_core::ports::{CaptureRepo, Clock, KnowledgeWrite};
use letopis_core::repeat::{Repeat, RepeatRule};
use letopis_engine::answer::Bayun;
use letopis_testkit::{Hook, HookedStore};
use serde_json::json;
use std::sync::Arc;

/// Seeds one item from `capture` (as a filing run would: the `item_captures` link),
/// with a body and a price, and returns its id.
async fn seed_in_capture(tb: &Testbed, capture: CaptureId, title: &str, body: &str) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Note, title);
    draft.body = body.to_string();
    tb.seed_draft_in(draft, Some(capture), tb.clock.now()).await
}

/// Answers `question` against `capture` with a fixed reply and returns the first
/// request's user text — the rendered prompt the model saw.
async fn prompt_of(tb: &Testbed, capture: CaptureId, question: &str) -> String {
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    Bayun::new(tb.deps())
        .answer_full(&tb.load(capture).await, question)
        .await
        .unwrap();
    let requests = tb.models.requests_for(Role::Chat);
    requests[0].user.clone()
}

/// 1. A priced item found by topic shows its price, and the body past the old 150-char
///    cut is visible: the token budget replaced the fixed cut.
#[tokio::test]
async fn a_priced_item_found_by_topic_shows_its_price() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Note, "GPU prices");
    draft.price = Some("450 €".to_string());
    // A body well past the old 150-char cut, with the detail that must survive.
    draft.body = "A long note about graphics card prices. ".repeat(10)
        + "The 4070 went for 450 euros in December.";
    let _ = tb.seed_draft(draft).await;
    let capture = tb
        .save_enriched_capture("what did graphics cards cost?")
        .await;

    let prompt = prompt_of(&tb, capture, "what did graphics cards cost?").await;

    assert!(
        prompt.contains("price: 450 €"),
        "the price is shown: {prompt}"
    );
    assert!(
        prompt.contains("The 4070 went for 450 euros in December."),
        "the body past the old 150-char cut is shown: {prompt}"
    );
}

/// 2. An item filed from the current capture is always in the context:
///    "rtx 4070 12gb" just filed shows up even though the question shares no words with
///    it, so search alone would never find it.
#[tokio::test]
async fn items_filed_from_the_current_capture_are_always_in_context() {
    let tb = Testbed::new();
    let capture = tb.save_enriched_capture("bought a new graphics card").await;
    seed_in_capture(&tb, capture, "RTX 4070 12GB", "bought it today").await;

    let prompt = prompt_of(&tb, capture, "is it any good?").await;

    assert!(
        prompt.contains("RTX 4070 12GB"),
        "the just-filed item is in context: {prompt}"
    );
}

/// 3. The budget cuts items that do not fit, but never the always-in ones: with a tiny
///    budget the just-filed item stays and the search hits are cut.
#[tokio::test]
async fn the_budget_never_cuts_the_just_filed_item() {
    let tb = Testbed::new();
    let capture = tb.save_enriched_capture("bought a new graphics card").await;
    seed_in_capture(&tb, capture, "RTX 4070 12GB", "bought it today").await;
    // A search hit that shares words with the question, so it would otherwise show.
    tb.seed(ItemKind::Note, "a good note about it").await;
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));

    // 8 tokens ≈ 32 characters: only the always-in item fits.
    Bayun::with_tokens(tb.deps(), 8)
        .answer_full(&tb.load(capture).await, "is it any good?")
        .await
        .unwrap();
    let requests = tb.models.requests_for(Role::Chat);
    let prompt = &requests[0].user;

    assert!(
        prompt.contains("RTX 4070 12GB"),
        "the just-filed item survives a tiny budget: {prompt}"
    );
    assert!(
        !prompt.contains("a good note about it"),
        "the search hit that does not fit is cut: {prompt}"
    );
}

/// 4. Sensitivity comes from the items actually shown: a Sensitive item
/// cut by the budget does not make the request Sensitive — on a cloud-only deployment
/// that would fail the answer.
#[tokio::test]
async fn a_sensitive_item_past_the_budget_does_not_make_the_request_sensitive() {
    let tb = Testbed::new();
    // A strong Normal hit, and a Sensitive item that matches but does not fit.
    tb.seed(ItemKind::Note, "The note").await;
    let mut secret = ItemDraft::new(ItemKind::Note, "secret");
    secret.sensitivity = Sensitivity::Sensitive;
    secret.body = "a note about something secret".to_string();
    tb.seed_draft(secret).await;
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    let capture = tb.save_enriched_capture("what is the note?").await;

    // A budget that fits the first item's line but not the second's.
    Bayun::with_tokens(tb.deps(), 12)
        .answer_full(&tb.load(capture).await, "what is the note?")
        .await
        .unwrap();
    let request = &tb.models.requests_for(Role::Chat)[0];

    assert_eq!(
        request.sensitivity,
        Sensitivity::Normal,
        "the Sensitive item was cut by the budget, so the request stays Normal"
    );
}

/// 5. The hop keeps the live filter: a closed item linked to a live hit
/// stays out — the hop must not bring back what the search excluded. The close sits
/// outside the recently-closed window, so the only way it could come
/// back is the hop itself.
#[tokio::test]
async fn the_hop_does_not_bring_back_closed_items() {
    let tb = Testbed::new();
    // Everything seeded before the window opens; the question is asked after it.
    tb.clock.set("2026-11-01T10:00:00Z".parse().unwrap());
    let laptop = tb.seed(ItemKind::Note, "work laptop").await;
    let hp = tb.seed(ItemKind::Note, "LG printer").await;
    tb.set_status(hp, ItemStatus::Done).await;
    let link = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Link {
            from: ItemRef::Existing(laptop),
            to: ItemRef::Existing(hp),
            relation: Relation::About,
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(link, tb.clock.now()).await.unwrap();
    tb.clock.set("2026-12-08T10:00:00Z".parse().unwrap());
    let capture = tb
        .save_enriched_capture("tell me about the work laptop")
        .await;

    let prompt = prompt_of(&tb, capture, "tell me about the work laptop").await;

    assert!(prompt.contains("work laptop"), "the hit is shown: {prompt}");
    assert!(
        !prompt.contains("LG printer"),
        "the closed linked item stays out: {prompt}"
    );
}

/// 6. The fill order puts named people and projects before the hits: a
/// named person's item survives a small budget that the old hits-first order cut.
#[tokio::test]
async fn a_named_persons_item_survives_a_small_budget() {
    let tb = Testbed::new();
    let ivan = tb.seed(ItemKind::Person, "Ivan").await;
    let mut gift = ItemDraft::new(ItemKind::Note, "Ivan's gift idea");
    gift.person = Some(ItemRef::Existing(ivan));
    tb.seed_draft(gift).await;
    // A hit that matches the question, ranked ahead under the old hits-first order.
    tb.seed_with_body(
        ItemKind::Note,
        "The note",
        "a note about notes and more notes",
    )
    .await;
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    let capture = tb
        .save_enriched_capture("what does Ivan say about the note?")
        .await;

    // 29 tokens = 87 chars: the person (38 chars, incl. changed date) and the
    // named item (48 chars) fit; the lower hit (76 chars) does not. The budget
    // covers the date on every line while keeping the same cut.
    Bayun::with_tokens(tb.deps(), 29)
        .answer_full(
            &tb.load(capture).await,
            "what does Ivan say about the note?",
        )
        .await
        .unwrap();
    let prompt = &tb.models.requests_for(Role::Chat)[0].user;

    assert!(
        prompt.contains("Ivan's gift idea"),
        "the named person's item survives the small budget: {prompt}"
    );
}

/// 7. A 50 KB body does not fill everything: each body is capped to a
/// quarter of the budget in characters, so the other item still fits.
#[tokio::test]
async fn a_huge_body_does_not_fill_everything() {
    let tb = Testbed::new();
    tb.seed_with_body(ItemKind::Note, "Huge note", &"x".repeat(50_000))
        .await;
    tb.seed(ItemKind::Note, "Small note").await;
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    let capture = tb.save_enriched_capture("tell me about the note").await;

    Bayun::with_tokens(tb.deps(), 60)
        .answer_full(&tb.load(capture).await, "tell me about the note")
        .await
        .unwrap();
    let prompt = tb.models.requests_for(Role::Chat)[0].user.clone();

    assert!(
        prompt.contains("Small note"),
        "the other item still fits after the capped body: {prompt}"
    );
    assert!(
        !prompt.contains(&"x".repeat(1_000)),
        "the 50 KB body is capped, not shown whole"
    );
}

/// 8. One hop brings a linked item into the context: "blue cable"
///    shares no word with the question, so search alone would never find it — it is
///    there only because it is linked to the hit. (The negative case, a closed linked
///    item staying out, is test 5.)
#[tokio::test]
async fn the_hop_shows_a_linked_item() {
    let tb = Testbed::new();
    let laptop = tb.seed(ItemKind::Note, "work laptop").await;
    let cable = tb.seed(ItemKind::Note, "blue cable").await;
    let link = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Link {
            from: ItemRef::Existing(laptop),
            to: ItemRef::Existing(cable),
            relation: Relation::PartOf,
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(link, tb.clock.now()).await.unwrap();
    let capture = tb
        .save_enriched_capture("tell me about the work laptop")
        .await;

    let prompt = prompt_of(&tb, capture, "tell me about the work laptop").await;

    assert!(prompt.contains("work laptop"), "the hit is shown: {prompt}");
    assert!(
        prompt.contains("blue cable"),
        "the linked item comes in on the hop: {prompt}"
    );
}

/// The hop reads the hits' links in one batch: a hooked store that fails
/// `links` (the per-item read) still answers, and the linked item is in the
/// context — the batch replaced the per-hit loop without changing `related`.
#[tokio::test]
async fn the_answer_hop_reads_links_in_one_batch() {
    let tb = Testbed::new();
    let laptop = tb.seed(ItemKind::Note, "work laptop").await;
    let cable = tb.seed(ItemKind::Note, "blue cable").await;
    let link = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Link {
            from: ItemRef::Existing(laptop),
            to: ItemRef::Existing(cable),
            relation: Relation::PartOf,
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(link, tb.clock.now()).await.unwrap();
    let capture = tb
        .save_enriched_capture("tell me about the work laptop")
        .await;

    // The store fails the per-item read; the batched read must go through.
    let mut deps = tb.deps();
    deps.store = Arc::new(HookedStore::new(tb.store.clone(), |name| {
        if name == "links" {
            Hook::Fail(StoreError::Backend("links is down in this test".into()))
        } else {
            Hook::Pass
        }
    }));
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    Bayun::new(deps)
        .answer_full(&tb.load(capture).await, "tell me about the work laptop")
        .await
        .unwrap();
    let prompt = tb.models.requests_for(Role::Chat)[0].user.clone();

    assert!(
        prompt.contains("blue cable"),
        "the linked item is still in the context: {prompt}"
    );
}

/// The hop takes each hit's links in the order of the hits, not of the links'
/// creation: the second hit's link was created first, yet the first hit's linked
/// item comes in first. Walking the batched links in their created order would
/// reverse the two.
#[tokio::test]
async fn the_hop_takes_links_in_the_order_of_the_hits() {
    let tb = Testbed::new();
    // hit1's title matches two question words, hit2's one: hit1 ranks first.
    let hit1 = tb.seed(ItemKind::Note, "work laptop").await;
    let hit2 = tb.seed(ItemKind::Note, "laptop").await;
    let screwdriver = tb.seed(ItemKind::Note, "screwdriver").await;
    let spare = tb.seed(ItemKind::Note, "spare cable").await;
    // The second hit's link first, the first hit's link after: the created
    // order is the reverse of the hits' order.
    let first = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Link {
            from: ItemRef::Existing(hit2),
            to: ItemRef::Existing(spare),
            relation: Relation::About,
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store
        .apply(first, tb.clock.now() - SignedDuration::from_mins(5))
        .await
        .unwrap();
    let second = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Link {
            from: ItemRef::Existing(hit1),
            to: ItemRef::Existing(screwdriver),
            relation: Relation::About,
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(second, tb.clock.now()).await.unwrap();
    let capture = tb
        .save_enriched_capture("tell me about the work laptop")
        .await;

    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    Bayun::new(tb.deps())
        .answer_full(&tb.load(capture).await, "tell me about the work laptop")
        .await
        .unwrap();
    let prompt = tb.models.requests_for(Role::Chat)[0].user.clone();

    let screwdriver_at = prompt
        .find("screwdriver")
        .expect("the first hit's linked item is in the context");
    let spare_at = prompt
        .find("spare cable")
        .expect("the second hit's linked item is in the context");
    assert!(
        screwdriver_at < spare_at,
        "the hits' order decides, not the links' created order: {prompt}"
    );
}

/// 9. "what GPU do I have?" — the live Things ride in the answer
///    context even though the question shares no word with them (search alone would
///    never find them): the specs show, marked as owned. A sold Thing is not the
///    owner's to answer with, so it stays out — sold outside the recently-closed
///    window, where the inventory rule is the only one that could
///    bring it back.
#[tokio::test]
async fn a_question_about_what_you_own_sees_your_things() {
    let tb = Testbed::new();
    // Everything seeded before the window opens; the question is asked after it.
    tb.clock.set("2026-11-01T10:00:00Z".parse().unwrap());
    let mut thing = ItemDraft::new(ItemKind::Thing, "Main PC");
    thing.body = "Nvidia card 10 GB, 750 W power supply".to_string();
    tb.seed_draft(thing).await;
    let mut sold = ItemDraft::new(ItemKind::Thing, "Old laptop");
    sold.body = "the one I sold last year".to_string();
    let sold_id = tb.seed_draft(sold).await;
    tb.set_status(sold_id, ItemStatus::Sold).await;
    tb.clock.set("2026-12-08T10:00:00Z".parse().unwrap());
    let capture = tb.save_enriched_capture("what GPU do I have?").await;

    let prompt = prompt_of(&tb, capture, "what GPU do I have?").await;

    assert!(
        prompt.contains("Main PC"),
        "the Thing is in context: {prompt}"
    );
    assert!(
        prompt.contains("Nvidia card 10 GB"),
        "its specs are shown: {prompt}"
    );
    assert!(
        prompt.contains("status: owned"),
        "the Thing is marked owned: {prompt}"
    );
    assert!(
        !prompt.contains("Old laptop"),
        "the sold Thing stays out: {prompt}"
    );
}

/// 10. One Sensitive Thing must not make every answer Sensitive: the
///    question is Normal, so the Sensitive Thing stays out and the request stays
///    Normal — while the Normal Thing is still there (the dates-that-come-back rule).
#[tokio::test]
async fn a_sensitive_thing_does_not_make_the_request_sensitive() {
    let tb = Testbed::new();
    let mut normal = ItemDraft::new(ItemKind::Thing, "Main PC");
    normal.body = "Nvidia card 10 GB".to_string();
    tb.seed_draft(normal).await;
    let mut secret = ItemDraft::new(ItemKind::Thing, "Secret device");
    secret.body = "a thing nobody may see".to_string();
    secret.sensitivity = Sensitivity::Sensitive;
    tb.seed_draft(secret).await;
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    let capture = tb.save_enriched_capture("what GPU do I have?").await;

    Bayun::new(tb.deps())
        .answer_full(&tb.load(capture).await, "what GPU do I have?")
        .await
        .unwrap();
    let request = &tb.models.requests_for(Role::Chat)[0];

    assert_eq!(
        request.sensitivity,
        Sensitivity::Normal,
        "the Sensitive Thing did not make the request Sensitive"
    );
    let prompt = &request.user;
    assert!(
        prompt.contains("Main PC"),
        "the Normal Thing is still there: {prompt}"
    );
    assert!(
        !prompt.contains("Secret device"),
        "the Sensitive Thing stays out: {prompt}"
    );
}

/// 11. Things must not push the dates that come back out of the
///    context: the date is pushed before the inventory, so a small budget that would
///    otherwise fill with Things still shows the date.
#[tokio::test]
async fn the_things_do_not_crowd_out_the_upcoming_date() {
    let tb = Testbed::new();
    // A recurring date: its line rides the context structurally, whatever the question.
    let mut birthday = ItemDraft::new(ItemKind::Event, "Mira's birthday");
    birthday.due = Some("2026-12-20".parse().unwrap());
    birthday.repeat = Some(Repeat {
        rule: RepeatRule::Yearly,
        end: None,
        lead_days: None,
    });
    tb.seed_draft(birthday).await;
    // Several Things that would fill a small budget on their own.
    for title in ["Laser printer", "Monitor", "Keyboard"] {
        let mut thing = ItemDraft::new(ItemKind::Thing, title);
        thing.body = "the owner's".to_string();
        tb.seed_draft(thing).await;
    }
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    let capture = tb.save_enriched_capture("what is coming up?").await;

    // A small budget: the date fits, the Things are cut.
    Bayun::with_tokens(tb.deps(), 25)
        .answer_full(&tb.load(capture).await, "what is coming up?")
        .await
        .unwrap();
    let prompt = tb.models.requests_for(Role::Chat)[0].user.clone();

    assert!(
        prompt.contains("Mira's birthday"),
        "the upcoming date is in the context: {prompt}"
    );
}

/// A waiting intention rides in the answer context whatever the question's words: the question shares no word with it, yet it is listed with its condition;
/// a dormant one rides too, and a `Sensitive` waiting one stays out without making
/// the request Sensitive (the Things' rule).
#[tokio::test]
async fn waiting_items_are_in_the_context_whatever_the_question() {
    let tb = Testbed::new();
    let mut lens = ItemDraft::new(ItemKind::Intention, "New lens");
    lens.waiting_on = Some("money / bonus".to_string());
    tb.seed_draft(lens).await;
    let mut old_wish = ItemDraft::new(ItemKind::Intention, "Old wish");
    old_wish.waiting_on = Some("a sale".to_string());
    old_wish.dormant = true;
    tb.seed_draft(old_wish).await;
    let mut secret = ItemDraft::new(ItemKind::Intention, "Special treatment");
    secret.waiting_on = Some("money".to_string());
    secret.sensitivity = Sensitivity::Sensitive;
    tb.seed_draft(secret).await;
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    // The question shares no word with any of the three.
    let capture = tb.save_enriched_capture("what is the weather?").await;

    Bayun::new(tb.deps())
        .answer_full(&tb.load(capture).await, "what is the weather?")
        .await
        .unwrap();
    let request = &tb.models.requests_for(Role::Chat)[0];

    assert_eq!(
        request.sensitivity,
        Sensitivity::Normal,
        "the Sensitive waiting item did not make the request Sensitive"
    );
    let prompt = &request.user;
    assert!(
        prompt.contains("New lens"),
        "the waiting intention is in the context: {prompt}"
    );
    assert!(
        prompt.contains("waits on: money / bonus"),
        "its condition rides the line: {prompt}"
    );
    assert!(
        prompt.contains("Old wish"),
        "the dormant one rides too: {prompt}"
    );
    assert!(
        !prompt.contains("Special treatment"),
        "the Sensitive one stays out: {prompt}"
    );
}

/// A dormant intention without a condition stays out: nothing else brings it in —
/// it is not a Thing, not a date that comes back, not closed, and the question
/// matches no word of it, so the waiting query's condition filter is the only thing
/// that could show it.
#[tokio::test]
async fn a_dormant_intention_without_a_condition_stays_out() {
    let tb = Testbed::new();
    let mut old_wish = ItemDraft::new(ItemKind::Intention, "Old wish");
    old_wish.dormant = true;
    tb.seed_draft(old_wish).await;
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    let capture = tb.save_enriched_capture("what is the weather?").await;

    let prompt = prompt_of(&tb, capture, "what is the weather?").await;

    assert!(
        !prompt.contains("Old wish"),
        "the dormant intention without a condition stays out: {prompt}"
    );
}

/// The waiting slice stops at thirty: the thirty-first waiting intention is cut,
/// the newest thirty ride.
#[tokio::test]
async fn the_waiting_slice_stops_at_thirty() {
    let tb = Testbed::new();
    // Seeded an hour apart, so "newest first" is decided by the clock, not the id.
    for n in 0..31 {
        let mut want = ItemDraft::new(ItemKind::Intention, format!("Want {n}"));
        want.waiting_on = Some("money".to_string());
        tb.seed_draft(want).await;
        tb.clock.advance(SignedDuration::from_hours(1));
    }
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    let capture = tb.save_enriched_capture("what is the weather?").await;

    let prompt = prompt_of(&tb, capture, "what is the weather?").await;

    assert!(
        prompt.contains("\"Want 30\""),
        "the newest waiting intention is in: {prompt}"
    );
    assert!(
        !prompt.contains("\"Want 0\""),
        "the thirty-first (oldest) waiting intention is cut: {prompt}"
    );
}

/// The waiting items ride between the dates that come back and the Things: the
/// upcoming date first, then the waiting intention, then the Thing.
#[tokio::test]
async fn the_waiting_items_ride_between_the_dates_and_the_things() {
    let tb = Testbed::new();
    let mut birthday = ItemDraft::new(ItemKind::Event, "Mira's birthday");
    birthday.due = Some("2026-12-20".parse().unwrap());
    birthday.repeat = Some(Repeat {
        rule: RepeatRule::Yearly,
        end: None,
        lead_days: None,
    });
    tb.seed_draft(birthday).await;
    let mut lens = ItemDraft::new(ItemKind::Intention, "New lens");
    lens.waiting_on = Some("money".to_string());
    tb.seed_draft(lens).await;
    // An empty body: no word of the Thing matches the question, so only the
    // inventory rule can bring it in.
    tb.seed(ItemKind::Thing, "Main PC").await;
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    let capture = tb.save_enriched_capture("what is the weather?").await;

    let prompt = prompt_of(&tb, capture, "what is the weather?").await;

    let date = prompt
        .find("Mira's birthday")
        .expect("the upcoming date is there");
    let waiting = prompt
        .find("New lens")
        .expect("the waiting intention is there");
    let things = prompt.find("Main PC").expect("the Thing is there");
    assert!(
        date < waiting && waiting < things,
        "the order is dates, waiting, Things: {date}, {waiting}, {things}"
    );
}

/// Seeds a waiting `Normal` intention whose picture comes from a `Sensitive` capture,
/// and returns the capture id.
async fn seed_waiting_with_sensitive_picture(tb: &Testbed) -> CaptureId {
    let picture = tb
        .save_capture_at(
            "look at my blood pressure monitor",
            Sensitivity::Sensitive,
            tb.clock.now(),
        )
        .await;
    tb.store
        .set_enrichment(
            picture,
            &Enrichment {
                transcript: None,
                pages: Vec::new(),
                images: vec![ImageNote {
                    sha256: "monitor-pic".to_string(),
                    description: "a blood pressure monitor".to_string(),
                }],
                documents: Vec::new(),
            },
        )
        .await
        .unwrap();
    let mut lens = ItemDraft::new(ItemKind::Intention, "New lens");
    lens.waiting_on = Some("money".to_string());
    tb.seed_draft_in(lens, Some(picture), tb.clock.now()).await;
    picture
}

/// A waiting item whose picture comes from a `Sensitive` capture, with a question that
/// matches no word of it: the item only rides in the context, so its stricter picture
/// is left out and raises nothing — the request stays `Normal`.
#[tokio::test]
async fn a_waiting_items_sensitive_picture_does_not_make_the_request_sensitive() {
    let tb = Testbed::new();
    seed_waiting_with_sensitive_picture(&tb).await;
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    let capture = tb.save_enriched_capture("what is the weather?").await;

    Bayun::new(tb.deps())
        .answer_full(&tb.load(capture).await, "what is the weather?")
        .await
        .unwrap();
    let request = &tb.models.requests_for(Role::Chat)[0];

    assert_eq!(
        request.sensitivity,
        Sensitivity::Normal,
        "the stricter picture did not make the request Sensitive"
    );
    assert!(
        !request.user.contains("a blood pressure monitor"),
        "the picture is left out: {}",
        request.user
    );
    assert!(
        request.user.contains("New lens"),
        "the waiting item still rides: {}",
        request.user
    );
}

/// The same item matched by the question: it was found for the question, so its
/// picture comes along and raises the request — today's rule.
#[tokio::test]
async fn the_same_item_matched_by_the_question_brings_its_picture() {
    let tb = Testbed::new();
    seed_waiting_with_sensitive_picture(&tb).await;
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    let capture = tb.save_enriched_capture("what about the new lens?").await;

    Bayun::new(tb.deps())
        .answer_full(&tb.load(capture).await, "what about the new lens?")
        .await
        .unwrap();
    let request = &tb.models.requests_for(Role::Chat)[0];

    assert_eq!(
        request.sensitivity,
        Sensitivity::Sensitive,
        "the found item's picture raises the request"
    );
    assert!(
        request.user.contains("a blood pressure monitor"),
        "the picture comes along: {}",
        request.user
    );
}

/// Seeds a waiting `Normal` intention whose document text comes from a `Sensitive`
/// capture — no picture — and returns the capture id.
async fn seed_waiting_with_sensitive_document(tb: &Testbed) -> CaptureId {
    let doc_capture = tb
        .save_capture_at(
            "look at my blood pressure log",
            Sensitivity::Sensitive,
            tb.clock.now(),
        )
        .await;
    tb.store
        .set_enrichment(
            doc_capture,
            &Enrichment {
                transcript: None,
                pages: Vec::new(),
                images: Vec::new(),
                documents: vec![DocumentText {
                    name: Some("pressure.txt".to_string()),
                    mime: "text/plain".to_string(),
                    text: "the budget table says 40 leva".to_string(),
                    sha256: "doc-1".to_string(),
                }],
            },
        )
        .await
        .unwrap();
    let mut lens = ItemDraft::new(ItemKind::Intention, "New lens");
    lens.waiting_on = Some("money".to_string());
    tb.seed_draft_in(lens, Some(doc_capture), tb.clock.now())
        .await;
    doc_capture
}

/// A document's text of a `Sensitive` capture, behind a waiting item the question
/// matches no word of: the capture is not brought, so the text stays out and the
/// request stays `Normal` (fix).
#[tokio::test]
async fn a_waiting_items_sensitive_document_does_not_leak_into_the_request() {
    let tb = Testbed::new();
    seed_waiting_with_sensitive_document(&tb).await;
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    let capture = tb.save_enriched_capture("what is the weather?").await;

    Bayun::new(tb.deps())
        .answer_full(&tb.load(capture).await, "what is the weather?")
        .await
        .unwrap();
    let request = &tb.models.requests_for(Role::Chat)[0];

    assert_eq!(
        request.sensitivity,
        Sensitivity::Normal,
        "the document's capture did not make the request Sensitive"
    );
    assert!(
        !request.user.contains("the budget table says 40 leva"),
        "the document text is left out: {}",
        request.user
    );
    assert!(
        request.user.contains("New lens"),
        "the waiting item still rides: {}",
        request.user
    );
}

/// The same item matched by the question: it was found for the question, so the
/// document's text comes along — and the brought capture raises the request even
/// though it carries no picture (fix).
#[tokio::test]
async fn the_same_item_matched_by_the_question_brings_its_document() {
    let tb = Testbed::new();
    seed_waiting_with_sensitive_document(&tb).await;
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    let capture = tb.save_enriched_capture("what about the new lens?").await;

    Bayun::new(tb.deps())
        .answer_full(&tb.load(capture).await, "what about the new lens?")
        .await
        .unwrap();
    let request = &tb.models.requests_for(Role::Chat)[0];

    assert_eq!(
        request.sensitivity,
        Sensitivity::Sensitive,
        "the document-only capture raises the request"
    );
    assert!(
        request.user.contains("the budget table says 40 leva"),
        "the document text comes along: {}",
        request.user
    );
}

/// A Thing linked to the search hit: the hop counts it found even though the inventory
/// pushed it first, so its picture from a `Sensitive` capture comes along and raises
/// the request (fix).
#[tokio::test]
async fn a_hop_item_is_found_even_when_the_context_already_has_it() {
    let tb = Testbed::new();
    // The Thing with a picture from a Sensitive capture.
    let picture = tb
        .save_capture_at(
            "look at my workstation",
            Sensitivity::Sensitive,
            tb.clock.now(),
        )
        .await;
    tb.store
        .set_enrichment(
            picture,
            &Enrichment {
                transcript: None,
                pages: Vec::new(),
                images: vec![ImageNote {
                    sha256: "desk-pic".to_string(),
                    description: "a standing desk".to_string(),
                }],
                documents: Vec::new(),
            },
        )
        .await
        .unwrap();
    let workstation = tb
        .seed_draft_in(
            ItemDraft::new(ItemKind::Thing, "Workstation"),
            Some(picture),
            tb.clock.now(),
        )
        .await;
    // A note the question matches, linked to the Thing.
    let mat = tb.seed(ItemKind::Note, "The desk mat").await;
    let link = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Link {
            from: ItemRef::Existing(mat),
            to: ItemRef::Existing(workstation),
            relation: Relation::About,
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(link, tb.clock.now()).await.unwrap();
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    let capture = tb.save_enriched_capture("what about the desk mat?").await;

    Bayun::new(tb.deps())
        .answer_full(&tb.load(capture).await, "what about the desk mat?")
        .await
        .unwrap();
    let request = &tb.models.requests_for(Role::Chat)[0];

    assert_eq!(
        request.sensitivity,
        Sensitivity::Sensitive,
        "the hop marked the Thing found, so its picture raises the request"
    );
    assert!(
        request.user.contains("a standing desk"),
        "the picture comes along: {}",
        request.user
    );
}

/// The items of a named person carry their pictures: the question names the person,
/// so `add_named` counts them found and the pictures come along (fix).
#[tokio::test]
async fn a_named_persons_items_carry_their_pictures() {
    let tb = Testbed::new();
    let picture = tb
        .save_capture_at(
            "look at my blood pressure monitor",
            Sensitivity::Sensitive,
            tb.clock.now(),
        )
        .await;
    tb.store
        .set_enrichment(
            picture,
            &Enrichment {
                transcript: None,
                pages: Vec::new(),
                images: vec![ImageNote {
                    sha256: "monitor-pic".to_string(),
                    description: "a blood pressure monitor".to_string(),
                }],
                documents: Vec::new(),
            },
        )
        .await
        .unwrap();
    let ivan = tb.seed(ItemKind::Person, "Ivan").await;
    let mut gift = ItemDraft::new(ItemKind::Note, "The present");
    gift.person = Some(ItemRef::Existing(ivan));
    tb.seed_draft_in(gift, Some(picture), tb.clock.now()).await;
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    let capture = tb.save_enriched_capture("what does Ivan say?").await;

    Bayun::new(tb.deps())
        .answer_full(&tb.load(capture).await, "what does Ivan say?")
        .await
        .unwrap();
    let request = &tb.models.requests_for(Role::Chat)[0];

    assert_eq!(
        request.sensitivity,
        Sensitivity::Sensitive,
        "the named person's item's picture raises the request"
    );
    assert!(
        request.user.contains("a blood pressure monitor"),
        "the picture comes along: {}",
        request.user
    );
}

/// An item this message filed counts as found: its older `Sensitive` picture comes
/// along even though the search hits no word of the item (fix).
#[tokio::test]
async fn an_item_the_message_filed_counts_as_found() {
    let tb = Testbed::new();
    // The older Sensitive capture with the picture.
    let picture = tb
        .save_capture_at(
            "look at my blood pressure monitor",
            Sensitivity::Sensitive,
            tb.clock.now(),
        )
        .await;
    tb.store
        .set_enrichment(
            picture,
            &Enrichment {
                transcript: None,
                pages: Vec::new(),
                images: vec![ImageNote {
                    sha256: "monitor-pic".to_string(),
                    description: "a blood pressure monitor".to_string(),
                }],
                documents: Vec::new(),
            },
        )
        .await
        .unwrap();
    let mut lens = ItemDraft::new(ItemKind::Intention, "New lens");
    lens.waiting_on = Some("money".to_string());
    tb.seed_draft_in(lens, Some(picture), tb.clock.now()).await;
    // The message files: a repeats verdict on the waiting item links it to this capture.
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [],
            "verdicts": [{"item": 1, "verdict": "repeats", "details": null, "price": null}],
            "met": [], "preferences": [], "word_fixes": []
        }),
    );
    let (filed, run) = tb.file("the money question again").await;
    assert!(run.is_some(), "the filing applied");
    // The answer's question matches no word of the item; only the filed rule can
    // bring it in.
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));

    Bayun::new(tb.deps())
        .answer_full(&tb.load(filed).await, "the money question again")
        .await
        .unwrap();
    let request = &tb.models.requests_for(Role::Chat)[0];

    assert_eq!(
        request.sensitivity,
        Sensitivity::Sensitive,
        "the filed item counts as found, so its picture raises the request"
    );
    assert!(
        request.user.contains("a blood pressure monitor"),
        "the picture comes along: {}",
        request.user
    );
}

/// A dated item's line in the answer context carries its time of day, so an
/// answer about "the landlord meeting" can say when it is.
#[tokio::test]
async fn an_item_line_shows_its_time_of_day() {
    let tb = Testbed::new();
    let mut meeting = ItemDraft::new(ItemKind::Event, "Landlord meeting");
    meeting.due = Some("2026-12-18".parse().unwrap());
    meeting.due_time = Some("10:00".parse().unwrap());
    tb.seed_draft(meeting).await;
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    let capture = tb
        .save_enriched_capture("when is the landlord meeting?")
        .await;

    Bayun::new(tb.deps())
        .answer_full(&tb.load(capture).await, "when is the landlord meeting?")
        .await
        .unwrap();
    let prompt = tb.models.requests_for(Role::Chat)[0].user.clone();

    assert!(
        prompt.contains("due 2026-12-18 10:00"),
        "the time of day shows beside the date: {prompt}"
    );
}

/// 12. A project among the top hits brings its items: the question
///    never names the project whole, so only the search finds it — and the list under
///    it comes in with it. A closed member stays out, like every other closed item —
///    closed outside the recently-closed window, where the hit's member
///    list is the only path that could bring it back.
#[tokio::test]
async fn a_project_among_the_hits_brings_its_items() {
    let tb = Testbed::new();
    // Everything seeded before the window opens; the question is asked after it.
    tb.clock.set("2026-11-01T10:00:00Z".parse().unwrap());
    let board = tb.seed(ItemKind::Project, "Board games").await;
    let mut list = ItemDraft::new(ItemKind::Note, "Tintin list");
    list.project = Some(ItemRef::Existing(board));
    tb.seed_draft(list).await;
    let mut closed = ItemDraft::new(ItemKind::Note, "MYRIAD rules");
    closed.project = Some(ItemRef::Existing(board));
    let closed_id = tb.seed_draft(closed).await;
    tb.set_status(closed_id, ItemStatus::Done).await;
    tb.clock.set("2026-12-08T10:00:00Z".parse().unwrap());
    let capture = tb
        .save_enriched_capture("what board stuff do I have?")
        .await;

    let prompt = prompt_of(&tb, capture, "what board stuff do I have?").await;

    assert!(prompt.contains("Board games"), "the hit is shown: {prompt}");
    assert!(
        prompt.contains("Tintin list"),
        "the hit project's live item comes in: {prompt}"
    );
    assert!(
        !prompt.contains("MYRIAD rules"),
        "the closed member stays out: {prompt}"
    );
}

/// 13. The order is the hit, then its items, then the next hit: the budget
///     fills in collected order, so a project's members must come at the project's own
///     place — after every hit they would sit behind the whole list.
#[tokio::test]
async fn a_project_hit_is_followed_by_its_items_and_then_the_next_hit() {
    let tb = Testbed::new();
    let board = tb.seed(ItemKind::Project, "Board games").await;
    let mut list = ItemDraft::new(ItemKind::Note, "Tintin list");
    list.project = Some(ItemRef::Existing(board));
    tb.seed_draft(list).await;
    // A lower hit: the word is in its body, not its title, so it ranks after the project.
    tb.seed_with_body(
        ItemKind::Note,
        "Game night notes",
        "we played board games on Friday",
    )
    .await;
    let capture = tb
        .save_enriched_capture("what board stuff do I have?")
        .await;

    let prompt = prompt_of(&tb, capture, "what board stuff do I have?").await;

    let project = prompt
        .find("project \"Board games\"")
        .expect("the hit project is shown");
    let member = prompt
        .find("note \"Tintin list\"")
        .expect("the member is shown");
    let lower = prompt
        .find("note \"Game night notes\"")
        .expect("the lower hit is shown");
    assert!(
        project < member && member < lower,
        "the order is the hit, its items, the next hit: {prompt}"
    );
}

/// 14. On a tight budget the project's items beat the lower hits: the
///     budget stops at the first item that does not fit, so members pushed behind the
///     whole hit list would be the ones cut.
#[tokio::test]
async fn on_a_tight_budget_a_project_hit_s_items_beat_the_lower_hits() {
    let tb = Testbed::new();
    let board = tb.seed(ItemKind::Project, "Board games").await;
    let mut list = ItemDraft::new(ItemKind::Note, "Tintin list");
    list.project = Some(ItemRef::Existing(board));
    tb.seed_draft(list).await;
    tb.seed_with_body(
        ItemKind::Note,
        "Game night notes",
        "we played board games on Friday",
    )
    .await;
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    let capture = tb
        .save_enriched_capture("what board stuff do I have?")
        .await;

    // 38 tokens = 114 chars: the project (46 chars, incl. changed date) and its
    // member (67 chars) fit; the lower hit (84 chars) does not. The budget
    // covers the date on every line while keeping the same cut.
    Bayun::with_tokens(tb.deps(), 38)
        .answer_full(&tb.load(capture).await, "what board stuff do I have?")
        .await
        .unwrap();
    let prompt = &tb.models.requests_for(Role::Chat)[0].user;

    assert!(
        prompt.contains("project \"Board games\""),
        "the hit is shown: {prompt}"
    );
    assert!(
        prompt.contains("note \"Tintin list\""),
        "the project's member comes in ahead of the lower hit: {prompt}"
    );
    assert!(
        !prompt.contains("Game night notes"),
        "the lower hit is the one cut: {prompt}"
    );
}

/// Recently closed items ride in every answer context: a task
/// closed 2 days ago shows up, with its status, on an unrelated question; one
/// closed 30 days ago does not; a removed item never does.
#[tokio::test]
async fn recently_closed_items_ride_in_the_context() {
    let tb = Testbed::new();
    // Closed 30 days before the question: seed and close it, then move on.
    tb.clock.set("2026-11-10T10:00:00Z".parse().unwrap());
    let old = tb.seed(ItemKind::Task, "Old oil change").await;
    tb.set_status(old, ItemStatus::Done).await;
    // Closed 2 days before the question — and one removed item.
    tb.clock.set("2026-12-08T10:00:00Z".parse().unwrap());
    let fresh = tb.seed(ItemKind::Task, "Fresh oil change").await;
    tb.set_status(fresh, ItemStatus::Done).await;
    let gone = tb.seed(ItemKind::Task, "Gone oil change").await;
    tb.set_status(gone, ItemStatus::Removed).await;
    // The question is asked 2 days after the fresh close.
    tb.clock.advance(SignedDuration::from_hours(2 * 24));
    let capture = tb
        .save_enriched_capture("What did I say about the bike?")
        .await;

    let prompt = prompt_of(&tb, capture, "What did I say about the bike?").await;

    assert!(
        prompt.contains("Fresh oil change"),
        "the task closed 2 days ago is in the context: {prompt}"
    );
    assert!(
        prompt.contains("status: done"),
        "its line shows the status: {prompt}"
    );
    assert!(
        !prompt.contains("Old oil change"),
        "the one closed 30 days ago is not: {prompt}"
    );
    assert!(
        !prompt.contains("Gone oil change"),
        "a removed item never is: {prompt}"
    );
}

/// A project whose source capture had a README: the answer context carries the README excerpt.
#[tokio::test]
async fn answer_context_includes_source_document_excerpt() {
    let tb = Testbed::new();
    let capture = tb
        .save_enriched_capture("I need to finish kavl.zz before summer")
        .await;
    let mut enrichment = tb.load(capture).await.enrichment;
    enrichment.documents = vec![letopis_core::capture::DocumentText {
        name: Some("README.md".to_string()),
        mime: "text/markdown".to_string(),
        text: "# kavl.zz\nA web app for finding ferries in Bulgaria. Shows ferry info, photos and weather."
            .to_string(),
        sha256: String::new(),
    }];
    tb.store.set_enrichment(capture, &enrichment).await.unwrap();

    let mut draft = ItemDraft::new(ItemKind::Project, "kavl.zz");
    draft.body = "Finish a basic version before summer.".to_string();
    tb.seed_draft_in(draft, Some(capture), tb.clock.now()).await;

    let ask = tb.save_enriched_capture("what is kavl.zz about?").await;
    let prompt = prompt_of(&tb, ask, "what is kavl.zz about?").await;

    assert!(prompt.contains("source file README.md"), "{prompt}");
    assert!(prompt.contains("finding ferries in Bulgaria"), "{prompt}");
}

/// The same source document is excerpted once per answer context, not once per item.
#[tokio::test]
async fn two_items_from_same_capture_get_one_document_excerpt() {
    let tb = Testbed::new();
    let capture = tb.save_enriched_capture("kavl.zz info").await;
    let mut enrichment = tb.load(capture).await.enrichment;
    enrichment.documents = vec![letopis_core::capture::DocumentText {
        name: Some("README.md".to_string()),
        mime: "text/markdown".to_string(),
        text: "A web app for finding ferries in Bulgaria.".to_string(),
        sha256: "abc123".to_string(),
    }];
    tb.store.set_enrichment(capture, &enrichment).await.unwrap();

    let mut a = ItemDraft::new(ItemKind::Project, "kavl.zz");
    a.body = "Finish before summer.".to_string();
    tb.seed_draft_in(a, Some(capture), tb.clock.now()).await;
    let mut b = ItemDraft::new(ItemKind::Note, "kavl.zz launch");
    b.body = "Launch before summer season.".to_string();
    tb.seed_draft_in(b, Some(capture), tb.clock.now()).await;

    let ask = tb.save_enriched_capture("what is kavl.zz about?").await;
    let prompt = prompt_of(&tb, ask, "what is kavl.zz about?").await;

    let count = prompt.matches("source file README.md").count();
    assert_eq!(count, 1, "{prompt}");
}

/// Seeds the shared-document setup: a `Sensitive` document capture, the waiting
/// `Normal` intention A linked to it (riding-only), the hit note the question
/// matches, and B "Budget sheet" linked to the hit and to the same capture
/// (found by the hop). Returns (A, B).
async fn seed_shared_document(tb: &Testbed) -> (ItemId, ItemId) {
    let doc = tb
        .save_capture_at(
            "look at my blood pressure log",
            Sensitivity::Sensitive,
            tb.clock.now(),
        )
        .await;
    tb.store
        .set_enrichment(
            doc,
            &Enrichment {
                transcript: None,
                pages: Vec::new(),
                images: Vec::new(),
                documents: vec![DocumentText {
                    name: Some("pressure.txt".to_string()),
                    mime: "text/plain".to_string(),
                    text: "the budget table says 40 leva".to_string(),
                    sha256: "doc-1".to_string(),
                }],
            },
        )
        .await
        .unwrap();
    // A: the waiting intention — riding-only, never found by the question.
    let mut a = ItemDraft::new(ItemKind::Intention, "New lens");
    a.waiting_on = Some("money".to_string());
    let a_id = tb.seed_draft_in(a, Some(doc), tb.clock.now()).await;
    // The hit the question matches.
    let hit = tb.seed(ItemKind::Note, "The mat").await;
    // B: found by the hop, shares the document capture with A.
    let b_id = tb
        .seed_draft_in(
            ItemDraft::new(ItemKind::Note, "Budget sheet"),
            Some(doc),
            tb.clock.now(),
        )
        .await;
    tb.store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![ChangeOp::Link {
                    from: ItemRef::Existing(hit),
                    to: ItemRef::Existing(b_id),
                    relation: Relation::About,
                    reason: "test fixture".to_string(),
                }],
                role: None,
                model: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
    (a_id, b_id)
}

/// A waiting item A and a found item B share one `Sensitive` document capture, and
/// the budget cuts B: A's line must not carry the text (fix) — the
/// rule holds per item, where the line is built, and the request stays `Normal`
/// because no shown item brings the capture.
#[tokio::test]
async fn a_shared_sensitive_document_stays_out_when_the_found_item_is_cut() {
    let tb = Testbed::new();
    seed_shared_document(&tb).await;
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    let capture = tb.save_enriched_capture("what about the mat?").await;

    // A budget that fits the hit and A's line but not B's: B is the cut one.
    Bayun::with_tokens(tb.deps(), 50)
        .answer_full(&tb.load(capture).await, "what about the mat?")
        .await
        .unwrap();
    let request = &tb.models.requests_for(Role::Chat)[0];

    assert!(
        request.user.contains("New lens"),
        "A is really shown: {}",
        request.user
    );
    assert!(
        !request.user.contains("Budget sheet"),
        "B is really cut: {}",
        request.user
    );
    assert!(
        !request.user.contains("the budget table says 40 leva"),
        "the text stays out: {}",
        request.user
    );
    assert_eq!(
        request.sensitivity,
        Sensitivity::Normal,
        "no shown item brings the capture, so the request stays Normal"
    );
}

/// The same setup with a budget that shows both: the text stands in B's line — the
/// found one — and never in A's, and the brought capture raises the request even
/// though it carries no picture (fix).
#[tokio::test]
async fn a_shared_sensitive_document_stands_in_the_found_items_line() {
    let tb = Testbed::new();
    seed_shared_document(&tb).await;
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    let capture = tb.save_enriched_capture("what about the mat?").await;

    Bayun::with_tokens(tb.deps(), 400)
        .answer_full(&tb.load(capture).await, "what about the mat?")
        .await
        .unwrap();
    let request = &tb.models.requests_for(Role::Chat)[0];

    assert_eq!(
        request.sensitivity,
        Sensitivity::Sensitive,
        "B brings the capture, so the request rises"
    );
    let mut in_b = false;
    let mut in_a = false;
    for line in request.user.lines() {
        if line.contains("Budget sheet") {
            in_b = line.contains("the budget table says 40 leva");
        }
        if line.contains("New lens") {
            in_a = line.contains("the budget table says 40 leva");
        }
    }
    assert!(in_b, "the text stands in B's line: {}", request.user);
    assert!(!in_a, "A's line carries no text: {}", request.user);
}

/// Seeds a waiting `Normal` intention whose capture carries both a picture and a
/// document at `level` — for the non-stricter half of the brought-captures rule.
async fn seed_waiting_with_capture(tb: &Testbed, level: Sensitivity) {
    let cap = tb
        .save_capture_at("look at my blood pressure log", level, tb.clock.now())
        .await;
    tb.store
        .set_enrichment(
            cap,
            &Enrichment {
                transcript: None,
                pages: Vec::new(),
                images: vec![ImageNote {
                    sha256: "monitor-pic".to_string(),
                    description: "a blood pressure monitor".to_string(),
                }],
                documents: vec![DocumentText {
                    name: Some("pressure.txt".to_string()),
                    mime: "text/plain".to_string(),
                    text: "the budget table says 40 leva".to_string(),
                    sha256: "doc-1".to_string(),
                }],
            },
        )
        .await
        .unwrap();
    let mut lens = ItemDraft::new(ItemKind::Intention, "New lens");
    lens.waiting_on = Some("money".to_string());
    tb.seed_draft_in(lens, Some(cap), tb.clock.now()).await;
}

/// A riding-only item brings a capture that is not stricter than the question (the
/// other half of the rule): a waiting item's picture and document
/// from a `Normal` capture are both there in a `Normal` request.
#[tokio::test]
async fn a_riding_item_bears_a_normal_capture_in_a_normal_request() {
    let tb = Testbed::new();
    seed_waiting_with_capture(&tb, Sensitivity::Normal).await;
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    let capture = tb.save_enriched_capture("what is the weather?").await;

    Bayun::new(tb.deps())
        .answer_full(&tb.load(capture).await, "what is the weather?")
        .await
        .unwrap();
    let request = &tb.models.requests_for(Role::Chat)[0];

    assert_eq!(
        request.sensitivity,
        Sensitivity::Normal,
        "the capture is no stricter than the question"
    );
    assert!(
        request.user.contains("a blood pressure monitor"),
        "the picture is there: {}",
        request.user
    );
    assert!(
        request.user.contains("the budget table says 40 leva"),
        "the document text is there: {}",
        request.user
    );
}

/// The same from a `Sensitive` capture in a `Sensitive` question: not stricter than
/// the question, so the picture and the document both ride and the request stands at
/// `Sensitive`.
#[tokio::test]
async fn a_riding_item_bears_a_sensitive_capture_in_a_sensitive_request() {
    let tb = Testbed::new();
    seed_waiting_with_capture(&tb, Sensitivity::Sensitive).await;
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));
    let capture = tb
        .save_capture_at(
            "what about my blood pressure log",
            Sensitivity::Sensitive,
            tb.clock.now(),
        )
        .await;

    Bayun::new(tb.deps())
        .answer_full(&tb.load(capture).await, "what about my blood pressure log")
        .await
        .unwrap();
    let request = &tb.models.requests_for(Role::Chat)[0];

    assert_eq!(
        request.sensitivity,
        Sensitivity::Sensitive,
        "the capture is the question's own level"
    );
    assert!(
        request.user.contains("a blood pressure monitor"),
        "the picture is there: {}",
        request.user
    );
    assert!(
        request.user.contains("the budget table says 40 leva"),
        "the document text is there: {}",
        request.user
    );
}

/// Without time words in the question, the newest match comes first: two notes
/// with the same title words, applied months apart — the newer one's line rides
/// above the older one's.
#[tokio::test]
async fn without_time_words_the_newest_match_comes_first() {
    let tb = Testbed::new();
    // The new note, applied in December (the testbed's clock), created first —
    // so its id does not give the answer; the old one, applied in June, after
    // it. Months apart, so recency decides.
    tb.seed_draft_in(
        ItemDraft::new(ItemKind::Note, "Telescope plan B"),
        None,
        tb.clock.now(),
    )
    .await;
    tb.clock.set("2026-06-01T10:00:00Z".parse().unwrap());
    tb.seed_draft_in(
        ItemDraft::new(ItemKind::Note, "Telescope plan A"),
        None,
        tb.clock.now(),
    )
    .await;
    // The question carries no time words.
    let capture = tb
        .save_enriched_capture("what do I know about telescope plans?")
        .await;

    let prompt = prompt_of(&tb, capture, "what do I know about telescope plans?").await;

    let fresh_at = prompt
        .find("Telescope plan B")
        .expect("the new note is shown");
    let old_at = prompt
        .find("Telescope plan A")
        .expect("the old note is shown");
    assert!(
        fresh_at < old_at,
        "the newer note's line is above the older one's: {prompt}"
    );
}

/// Applies one create as an `Import` run at `at`, the way the old-history import
/// applies its chunks, and returns the run's id.
async fn import_run(tb: &Testbed, title: &str, at: Timestamp) -> RunId {
    let set = ChangeSet {
        run: RunKind::Import,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Note, title),
            reason: "imported from old history".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(set, at).await.unwrap().run
}

/// The prompt names when the old history was imported, from the newest `Import` run
/// that stands: two chunks applied at different times, and the newer one's
/// time in the clock's zone is the one shown — never the older chunk's.
#[tokio::test]
async fn the_prompt_names_the_time_of_the_last_import() {
    let tb = Testbed::new();
    import_run(
        &tb,
        "Old note from the archive",
        "2026-12-01T09:30:00Z".parse().unwrap(),
    )
    .await;
    import_run(
        &tb,
        "Another old note",
        "2026-12-02T14:45:00Z".parse().unwrap(),
    )
    .await;
    let question = "what did I add since I imported?";
    let capture = tb.save_enriched_capture(question).await;

    let prompt = prompt_of(&tb, capture, question).await;

    assert!(
        prompt.contains("LAST IMPORT OF OLD HISTORY: 2026-12-02 16:45"),
        "the newest import's time is shown: {prompt}"
    );
    assert!(
        !prompt.contains("2026-12-01 11:30"),
        "the older chunk is not shown: {prompt}"
    );
}

/// With no `Import` run the fact is unknown and the prompt says `(none)` — the model
/// must say it knows of no import instead of guessing a date.
#[tokio::test]
async fn with_no_import_the_prompt_says_none() {
    let tb = Testbed::new();
    // An ordinary user run is not an import, so the fact stays unknown.
    tb.seed(ItemKind::Note, "a note of my own").await;
    let question = "what did I add since I imported?";
    let capture = tb.save_enriched_capture(question).await;

    let prompt = prompt_of(&tb, capture, question).await;

    assert!(
        prompt.contains("LAST IMPORT OF OLD HISTORY: (none)"),
        "no import says none: {prompt}"
    );
}

/// An undone import does not count: the newest run was undone, so the older
/// chunk that still stands gives the time.
#[tokio::test]
async fn an_undone_import_does_not_count() {
    let tb = Testbed::new();
    import_run(
        &tb,
        "Old note from the archive",
        "2026-11-03T08:15:00Z".parse().unwrap(),
    )
    .await;
    let newer = import_run(
        &tb,
        "Another old note",
        "2026-12-02T14:45:00Z".parse().unwrap(),
    )
    .await;
    tb.store
        .undo(UndoTarget::Run(newer), tb.clock.now())
        .await
        .unwrap();
    let question = "what did I add since I imported?";
    let capture = tb.save_enriched_capture(question).await;

    let prompt = prompt_of(&tb, capture, question).await;

    assert!(
        prompt.contains("LAST IMPORT OF OLD HISTORY: 2026-11-03 10:15"),
        "the undone import is skipped, the older one shown: {prompt}"
    );
}

/// An import run that changed nothing does not count: the newest run is
/// empty, so the time comes from the older chunk that did change something.
#[tokio::test]
async fn an_import_that_changed_nothing_does_not_count() {
    let tb = Testbed::new();
    import_run(
        &tb,
        "Old note from the archive",
        "2026-12-01T09:30:00Z".parse().unwrap(),
    )
    .await;
    tb.store
        .apply(
            ChangeSet {
                run: RunKind::Import,
                capture: None,
                ops: Vec::new(),
                role: None,
                model: None,
            },
            "2026-12-02T14:45:00Z".parse().unwrap(),
        )
        .await
        .unwrap();
    let question = "what did I add since I imported?";
    let capture = tb.save_enriched_capture(question).await;

    let prompt = prompt_of(&tb, capture, question).await;

    assert!(
        prompt.contains("LAST IMPORT OF OLD HISTORY: 2026-12-01 11:30"),
        "the empty run is skipped for the chunk that changed something: {prompt}"
    );
}

/// A failed read of the runs is the answer's error, never a `(none)` the model would
/// read as "no import". `filed_something` reads the same method and
/// tolerates its failure, so this fails only when the import's read is made tolerant
/// too — and then the model would be told there was no import when the log was down.
#[tokio::test]
async fn a_failed_read_of_the_import_runs_fails_the_answer() {
    let tb = Testbed::new();
    import_run(
        &tb,
        "Old note from the archive",
        "2026-12-01T09:30:00Z".parse().unwrap(),
    )
    .await;
    let question = "what did I add since I imported?";
    let capture = tb.save_enriched_capture(question).await;
    let mut deps = tb.deps();
    deps.store = Arc::new(HookedStore::new(tb.store.clone(), |name| {
        if name == "recent_runs" {
            Hook::Fail(StoreError::Backend("the change log is down".into()))
        } else {
            Hook::Pass
        }
    }));
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));

    let outcome = Bayun::new(deps)
        .answer_full(&tb.load(capture).await, question)
        .await;

    let err = outcome.expect_err("the failed read is the answer's error, not a silent (none)");
    assert!(
        err.to_string().contains("the change log is down"),
        "the error is the hooked one, not another read's: {err}"
    );
}
