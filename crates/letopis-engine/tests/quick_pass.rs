//! The quick pass against the in-memory store, a fake clock and scripted models.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use jiff::SignedDuration;
use jiff::tz::TimeZone;
use letopis_core::capture::CaptureStatus;
use letopis_core::change::{ItemDraft, RunKind, UndoTarget};
use letopis_core::error::ModelError;
use letopis_core::ids::{ItemId, TurnId};
use letopis_core::item::{ItemKind, ItemStatus, Sensitivity, Strength};
use letopis_core::model::Role;
use letopis_core::ports::{
    CaptureRepo, ChangeLogRead, Clock, ItemQuery, ItemRead, PreferenceRepo, TurnRepo,
    VocabularyRepo,
};
use letopis_core::prefs::VocabularyEntry;
use letopis_core::turn::{Speaker, Turn};
use letopis_engine::context::{self, FilingContext, NumberedItem, NumberedWaiting};
use letopis_engine::error::EngineError;
use letopis_engine::filing::{Intent, MetWaiting};
use letopis_engine::prompt;
use letopis_engine::quick_pass::QuickPass;
use letopis_engine::receipt;
use letopis_engine::undo::Undoer;
use letopis_testkit::filing::FilingReply;
use letopis_testkit::{Hook, HookedStore};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The quick pass prompt (same file, included here for the snapshot).
const TEMPLATE: &str = include_str!("../prompts/quick_pass.md");

/// Renders the prompt for `ctx`, as the pass does.
fn render(ctx: &FilingContext) -> String {
    let owned = ctx.prompt_values();
    let values: Vec<(&str, &str)> = owned
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    prompt::render(TEMPLATE, &values)
}

/// A fixed context for the snapshot: every section filled, one numbered item.
fn fixed_context() -> FilingContext {
    FilingContext {
        now_local: "Wednesday 2026-12-09 10:00 (Europe/Sofia)".to_string(),
        arrival: "typed on Discord".to_string(),
        message: "remind me to call Ivan about the bike on Friday".to_string(),
        recent: vec!["user: hello".to_string(), "bayun: hi!".to_string()],
        items: vec![NumberedItem {
            id: ItemId::new(),
            kind: ItemKind::Task,
            title: "Call the dentist".to_string(),
            line: "[1] task \"Call the dentist\" (due 2026-12-10) — call in the morning"
                .to_string(),
        }],
        waiting: vec![NumberedWaiting {
            id: ItemId::new(),
            number: 2,
            title: "New lens".to_string(),
            waiting_on: "money / bonus".to_string(),
            dormant: false,
            line: "[2] \"New lens\" waits on: money / bonus".to_string(),
        }],
        people: vec!["Ivan".to_string(), "Maria".to_string()],
        projects: vec!["The car — A diesel estate.".to_string()],
        topics: vec!["car (3)".to_string(), "trips (1)".to_string()],
        vocabulary: vec!["kubernetis → Kubernetes".to_string()],
        preferences: vec!["Trips are intentions in the project Trips".to_string()],
        waiting_values: vec!["money / bonus (2)".to_string()],
        me_excerpt: vec!["my brother is Ivan".to_string()],
        last_bayun_question: None,
        mention_lines: Vec::new(),
        sensitivity: Sensitivity::Normal,
    }
}

/// A reply that files nothing (chitchat), for tests that only care about the request.
fn chitchat_reply() -> Value {
    FilingReply::new("chitchat").build()
}

/// An empty context: every section says "(none)".
fn empty_context() -> FilingContext {
    FilingContext {
        now_local: "Wednesday 2026-12-09 10:00 (Europe/Sofia)".to_string(),
        arrival: "typed on Discord".to_string(),
        message: "hey".to_string(),
        ..Default::default()
    }
}

/// "remind me to call Ivan about the bike on Friday": a task with a due date and
/// a new person; the person is created and linked, the capture is `Filed`, and the
/// summary lists both.
#[tokio::test]
async fn new_task_and_new_person() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "task", "title": "Call Ivan about the bike", "details": null,
                "person": "Ivan", "project": null, "strength": null, "waiting_on": null,
                "due": "2026-12-11", "url": null, "price": null, "topics": ["bike"]
            }],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture("remind me to call Ivan about the bike on Friday")
        .await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    assert_eq!(tb.load(id).await.status, CaptureStatus::Filed);
    assert!(outcome.run.is_some(), "the change set was applied");
    assert!(
        outcome
            .summary
            .created
            .contains(&(ItemKind::Task, "Call Ivan about the bike".to_string()))
    );
    assert!(
        outcome
            .summary
            .created
            .contains(&(ItemKind::Person, "Ivan".to_string()))
    );
    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    let ivan = items
        .iter()
        .find(|item| item.kind == ItemKind::Person && item.title == "Ivan")
        .expect("Ivan was created");
    let task = items
        .iter()
        .find(|item| item.kind == ItemKind::Task)
        .expect("the task was created");
    assert_eq!(task.person, Some(ivan.id), "the task is linked to Ivan");
    assert_eq!(task.due, Some("2026-12-11".parse().unwrap()));
    assert_eq!(tb.models.requests_for(Role::QuickPass).len(), 1);
}

/// "The landlord meeting moved to 5 January, same time": the stored event's date moves,
/// its time of day stays — and a later message that gives a new time moves that too.
#[tokio::test]
async fn an_update_moves_the_date_and_keeps_the_time() {
    let tb = Testbed::new();
    let mut meeting = ItemDraft::new(ItemKind::Event, "Landlord meeting");
    meeting.due = Some("2026-12-18".parse().unwrap());
    meeting.due_time = Some("10:00".parse().unwrap());
    tb.seed_draft(meeting).await;

    // First capture only reads the list, so the item's number comes from the prompt.
    tb.models.answer_json(Role::QuickPass, chitchat_reply());
    let first = tb.save_enriched_capture("landlord meeting").await;
    QuickPass::new(tb.deps()).file(first).await.unwrap();
    let user = &tb.models.requests_for(Role::QuickPass)[0].user;
    let number = number_of(user, "Landlord meeting").expect("the meeting is listed");

    // Moved, same time: the update gives the new date and no time.
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [{
                "item": number, "status": null, "title": null, "details": null,
                "price": null, "due": "2027-01-05"
            }],
            "preferences": [], "word_fixes": []
        }),
    );
    let moved = tb
        .save_enriched_capture("the landlord meeting moved to january 5, same time")
        .await;
    QuickPass::new(tb.deps()).file(moved).await.unwrap();
    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    let meeting = items
        .iter()
        .find(|item| item.title == "Landlord meeting")
        .expect("the meeting exists");
    assert_eq!(meeting.due, Some("2027-01-05".parse().unwrap()));
    assert_eq!(
        meeting.due_time,
        Some("10:00".parse().unwrap()),
        "same time keeps the stored time"
    );

    // A new time moves with the date.
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [{
                "item": number, "status": null, "title": null, "details": null,
                "price": null, "due": "2027-01-06", "due_time": "15:00"
            }],
            "preferences": [], "word_fixes": []
        }),
    );
    let again = tb
        .save_enriched_capture("landlord meeting now on january 6 at 3 pm")
        .await;
    QuickPass::new(tb.deps()).file(again).await.unwrap();
    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    let meeting = items
        .iter()
        .find(|item| item.title == "Landlord meeting")
        .expect("the meeting exists");
    assert_eq!(meeting.due, Some("2027-01-06".parse().unwrap()));
    assert_eq!(
        meeting.due_time,
        Some("15:00".parse().unwrap()),
        "a new time rides with the new date"
    );
}

/// "It's at 3 pm instead": a message that only moves the time of day sets `due_time`
/// alone — the engine does not refuse it for the missing date, and the stored date
/// stands.
#[tokio::test]
async fn an_update_can_move_only_the_time() {
    let tb = Testbed::new();
    let mut meeting = ItemDraft::new(ItemKind::Event, "Landlord meeting");
    meeting.due = Some("2026-12-18".parse().unwrap());
    meeting.due_time = Some("10:00".parse().unwrap());
    tb.seed_draft(meeting).await;

    // First capture only reads the list, so the item's number comes from the prompt.
    tb.models.answer_json(Role::QuickPass, chitchat_reply());
    let first = tb.save_enriched_capture("landlord meeting").await;
    QuickPass::new(tb.deps()).file(first).await.unwrap();
    let user = &tb.models.requests_for(Role::QuickPass)[0].user;
    let number = number_of(user, "Landlord meeting").expect("the meeting is listed");

    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [{
                "item": number, "status": null, "title": null, "details": null,
                "price": null, "due": null, "due_time": "15:00"
            }],
            "preferences": [], "word_fixes": []
        }),
    );
    let later = tb
        .save_enriched_capture("the landlord meeting is at 3 pm instead")
        .await;
    QuickPass::new(tb.deps()).file(later).await.unwrap();

    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    let meeting = items
        .iter()
        .find(|item| item.title == "Landlord meeting")
        .expect("the meeting exists");
    assert_eq!(
        meeting.due_time,
        Some("15:00".parse().unwrap()),
        "the time-only update applied"
    );
    assert_eq!(
        meeting.due,
        Some("2026-12-18".parse().unwrap()),
        "the date the item already had stands"
    );
}

/// "landlord meeting Friday at 10": the event keeps its time of day beside its date,
/// as the store holds it and the receipt shows it.
#[tokio::test]
async fn an_event_keeps_its_time_of_day() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "event", "title": "Landlord meeting", "details": null,
                "person": null, "project": null, "strength": null, "waiting_on": null,
                "due": "2026-12-18", "due_time": "10:00", "url": null, "price": null,
                "topics": ["home"]
            }],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture("landlord meeting Friday at 10, at the flat")
        .await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    let event = items
        .iter()
        .find(|item| item.kind == ItemKind::Event)
        .expect("the event was created");
    assert_eq!(event.due, Some("2026-12-18".parse().unwrap()));
    assert_eq!(
        event.due_time,
        Some("10:00".parse().unwrap()),
        "the time of day rides with the date"
    );
}

/// A time of day without a date is refused with a clear message, so the pass can
/// repair: the item never reaches the store half-anchored.
#[tokio::test]
async fn a_time_of_day_without_a_date_asks_for_a_repair() {
    let tb = Testbed::new();
    let reply = json!({
        "intent": "capture", "question": null,
        "items": [{
            "kind": "event", "title": "Landlord meeting", "details": null,
            "person": null, "project": null, "strength": null, "waiting_on": null,
            "due": null, "due_time": "10:00", "url": null, "price": null, "topics": []
        }],
        "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
    });
    tb.models.answer_json(Role::QuickPass, reply.clone());
    tb.models.answer_json(Role::QuickPass, reply);
    let id = tb
        .save_enriched_capture("landlord meeting at 10 some time")
        .await;

    let result = QuickPass::new(tb.deps()).file(id).await;

    assert!(result.is_err(), "both replies are refused");
    let requests = tb.models.requests_for(Role::QuickPass);
    assert_eq!(requests.len(), 2, "exactly one repair attempt");
    assert!(
        requests[1].user.contains("gives a time of day but no date"),
        "the repair names the problem, got:\n{}",
        requests[1].user
    );
}

/// An item with project "the car" uses the existing Project item; no duplicate.
#[tokio::test]
async fn known_project_is_used_not_duplicated() {
    let tb = Testbed::new();
    let car = tb.seed(ItemKind::Project, "The car").await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "task", "title": "Fix the brake light", "details": null,
                "person": null, "project": "the car", "strength": null, "waiting_on": null,
                "due": null, "url": null, "price": null, "topics": ["car"]
            }],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture("the brake light on the car is out")
        .await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    let projects: Vec<_> = items
        .iter()
        .filter(|item| item.kind == ItemKind::Project)
        .collect();
    assert_eq!(projects.len(), 1, "no duplicate project");
    assert_eq!(projects[0].id, car);
    let task = items
        .iter()
        .find(|item| item.kind == ItemKind::Task)
        .expect("the task was created");
    assert_eq!(
        task.project,
        Some(car),
        "the task uses the existing project"
    );
    assert!(
        !outcome
            .summary
            .created
            .iter()
            .any(|(kind, ..)| *kind == ItemKind::Project),
        "the summary does not claim a new project"
    );
}

/// A `Sensitive` capture that changes a known project's summary raises the project,
/// like every other stored item (fix); the same summary again changes
/// nothing and raises nothing — no run applies.
#[tokio::test]
async fn a_sensitive_capture_raising_a_known_projects_summary() {
    let tb = Testbed::new();
    let car = tb
        .seed_with_body(ItemKind::Project, "The car", "A diesel estate.")
        .await;
    let reply = json!({
        "intent": "capture", "question": null, "items": [], "people": [],
        "projects": [{"name": "The car", "summary": "A diesel estate, new brakes"}],
        "updates": [], "preferences": [], "word_fixes": []
    });
    tb.models.answer_json(Role::QuickPass, reply.clone());
    let id = tb
        .save_capture_with("the car has new brakes", Sensitivity::Sensitive)
        .await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    let project = items
        .iter()
        .find(|item| item.id == car)
        .expect("the project");
    assert_eq!(project.body, "A diesel estate, new brakes");
    assert_eq!(
        project.sensitivity,
        Sensitivity::Sensitive,
        "the changed summary raises the project"
    );

    // The same summary again: the item already carries it, nothing changes, nothing
    // raises, no run applies.
    tb.models.answer_json(Role::QuickPass, reply);
    let again = tb
        .save_capture_with("the car has new brakes", Sensitivity::Sensitive)
        .await;
    let outcome = QuickPass::new(tb.deps()).file(again).await.unwrap();
    assert!(
        outcome.run.is_none(),
        "the same summary applies nothing: {:?}",
        outcome.run
    );
    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    let project = items
        .iter()
        .find(|item| item.id == car)
        .expect("the project");
    assert_eq!(project.sensitivity, Sensitivity::Sensitive);
}

/// The quick pass prompt's moving-a-date rule: a message that moves a
/// dated item updates that item's date in place, a new time comes with it, and
/// "same time" leaves the time the item already has.
#[test]
fn the_prompt_moves_a_date_in_place() {
    let prompt = render(&fixed_context());
    assert!(
        prompt.contains("MOVING A DATE"),
        "the moving-a-date rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("keeps the time the item already has"),
        "same time keeps the stored time: {prompt}"
    );
    assert!(
        prompt.contains("never a second item for"),
        "a moved date is an update, not a new item: {prompt}"
    );
}

/// The payment/renewal rule is in the prompt (no matching want → still file it).
#[tokio::test]
async fn prompt_carries_the_payment_renewal_rule() {
    let tb = Testbed::new();
    let id = tb
        .save_enriched_capture("paid the car insurance, 310 euro, renewed till Jan 2028")
        .await;
    tb.models.answer(Role::QuickPass, "not json");
    let _ = QuickPass::new(tb.deps()).file(id).await;
    let system = &tb.models.requests_for(Role::QuickPass)[0].system;
    assert!(
        system.contains("services and renewals"),
        "the payment rule covers services and renewals: {system}"
    );
    assert!(
        system.contains("physical thing the owner now has follows ORDERS"),
        "physical things go to ORDERS: {system}"
    );
    assert!(
        system.contains("one-off payment gets no due date, never an invented one"),
        "one-off payments must not invent a due date: {system}"
    );
}

/// A payment/renewal with no matching item files a note with price and due date.
#[tokio::test]
async fn a_payment_renewal_with_no_matching_item_is_filed() {
    let tb = Testbed::new();
    let id = tb
        .save_enriched_capture("paid the car insurance, 310 euro, renewed till Jan 2028")
        .await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture",
            "question": null,
            "items": [{
                "kind": "note",
                "title": "Car insurance",
                "details": "renewed till Jan 2028",
                "price": "310 EUR",
                "due": "2028-01-31",
                "person": null,
                "project": null,
                "strength": null,
                "waiting_on": null,
                "url": null,
                "topics": []
            }],
            "people": [],
            "projects": [],
            "updates": [],
            "verdicts": [],
            "met": [],
            "preferences": [],
            "word_fixes": []
        }),
    );

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();
    let run = outcome.run.expect("a run");
    let records = tb.store.run_changes(run.run).await.unwrap();
    let item_id = records
        .iter()
        .find_map(|r| match &r.op {
            letopis_core::change::ChangeOp::Create { .. } => r.item,
            _ => None,
        })
        .expect("a created item");
    let item = tb.store.item(item_id).await.unwrap().unwrap();
    assert_eq!(item.title, "Car insurance");
    assert_eq!(item.price.as_deref(), Some("310 EUR"));
    assert_eq!(item.due, Some(jiff::civil::date(2028, 1, 31)));
}

/// The correction message finds the earlier dentist task in the numbered items.
#[tokio::test]
async fn correction_message_lists_the_dentist_item_it_refers_to() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Task, "Call the dentist").await;
    let message = "No wait, scratch what I said about the dentist. I already have an appointment, it's on the 9th of January at 4.";
    let id = tb.save_enriched_capture(message).await;
    // One bad answer is enough to stop the pass and keep the request.
    tb.models.answer(Role::QuickPass, "not json");
    let _ = QuickPass::new(tb.deps()).file(id).await;
    let user = &tb.models.requests_for(Role::QuickPass)[0].user;
    assert!(
        number_of(user, "Call the dentist").is_some(),
        "the dentist task should be among the numbered items, got:\n{user}"
    );
}

/// An update by number: a task becomes `Done`, an intention `Achieved`.
/// The numbers are read from the rendered prompt (`requests[0].user`), not assumed from
/// a search order: the first run refuses both replies on purpose so the list can be read,
/// the second run on a fresh capture uses them.
#[tokio::test]
async fn updates_by_number() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Task, "Call the dentist").await;
    tb.seed(ItemKind::Intention, "Learn jiff").await;
    let message = "done: the call to the dentist, and the jiff lesson";
    let id = tb.save_enriched_capture(message).await;

    // First run: an unknown number, then garbage — the pass gives up, but its first
    // request is the rendered prompt the numbers come from.
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [{"item": 999, "status": "done", "title": null, "details": null, "price": null, "due": null}],
            "preferences": [], "word_fixes": []
        }),
    );
    tb.models.answer(Role::QuickPass, "still not json");
    let err = QuickPass::new(tb.deps()).file(id).await.unwrap_err();
    assert!(
        matches!(err, EngineError::Model(ModelError::BadResponse(_))),
        "got {err:?}"
    );

    let user = &tb.models.requests_for(Role::QuickPass)[0].user;
    let task_number = number_of(user, "Call the dentist").expect("the task is listed");
    let intention_number = number_of(user, "Learn jiff").expect("the intention is listed");

    // Second run on a fresh capture: nothing was applied, so the list is the same.
    let id2 = tb.save_enriched_capture(message).await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [
                {"item": task_number, "status": "done", "title": null, "details": null, "price": null, "due": null},
                {"item": intention_number, "status": "done", "title": null, "details": null, "price": null, "due": null}
            ],
            "preferences": [], "word_fixes": []
        }),
    );

    let outcome = QuickPass::new(tb.deps()).file(id2).await.unwrap();

    let items = tb
        .store
        .list_items(&ItemQuery {
            include_closed: true,
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    let task = items
        .iter()
        .find(|item| item.title == "Call the dentist")
        .expect("the task exists");
    assert_eq!(task.status, ItemStatus::Done);
    let intention = items
        .iter()
        .find(|item| item.title == "Learn jiff")
        .expect("the intention exists");
    assert_eq!(intention.status, ItemStatus::Achieved);
    assert_eq!(
        outcome.summary.closed,
        vec![
            "Call the dentist → done".to_string(),
            "Learn jiff → achieved".to_string()
        ]
    );
}

/// The number of the listed item whose title is `title`, read from the rendered prompt.
fn number_of(user: &str, title: &str) -> Option<usize> {
    user.lines()
        .find(|line| line.contains(&format!("\"{title}\"")))
        .and_then(|line| {
            let rest = line.trim_start().strip_prefix('[')?;
            let end = rest.find(']')?;
            rest[..end].parse().ok()
        })
}

/// A number that is not in the list gets one repair request; the second, valid
/// answer is applied.
#[tokio::test]
async fn a_bad_number_gets_one_repair() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Task, "Call the dentist").await;
    let id = tb.save_enriched_capture("the dentist call is done").await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [{"item": 9, "status": "done", "title": null, "details": null, "price": null, "due": null}],
            "preferences": [], "word_fixes": []
        }),
    );
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [{"item": 1, "status": "done", "title": null, "details": null, "price": null, "due": null}],
            "preferences": [], "word_fixes": []
        }),
    );

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    let requests = tb.models.requests_for(Role::QuickPass);
    assert_eq!(requests.len(), 2, "one repair attempt");
    assert!(
        requests[1].user.contains("Your reply was not valid"),
        "the repair explains itself"
    );
    assert!(
        requests[1].user.contains("item number 9"),
        "with the error from the first reply"
    );
    assert!(outcome.run.is_some(), "the second answer was applied");
    let items = tb
        .store
        .list_items(&ItemQuery {
            include_closed: true,
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(
        items
            .iter()
            .find(|item| item.title == "Call the dentist")
            .expect("the task exists")
            .status,
        ItemStatus::Done
    );
}

/// Garbage twice is a `BadResponse`; nothing is applied and the capture is still
/// `Enriched`.
#[tokio::test]
async fn garbage_twice_is_a_bad_response() {
    let tb = Testbed::new();
    tb.models.answer(Role::QuickPass, "sorry, I can't do that");
    tb.models.answer(Role::QuickPass, "still not json");
    let id = tb.save_enriched_capture("some message").await;

    let err = QuickPass::new(tb.deps()).file(id).await.unwrap_err();

    assert!(
        matches!(err, EngineError::Model(ModelError::BadResponse(_))),
        "got {err:?}"
    );
    assert_eq!(tb.models.requests_for(Role::QuickPass).len(), 2);
    assert_eq!(tb.load(id).await.status, CaptureStatus::Enriched);
    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    assert!(items.is_empty(), "nothing was applied");
    let runs = tb.store.recent_runs(None, 10).await.unwrap();
    assert!(runs.is_empty(), "no run was recorded");
}

/// Parseable JSON that fails `to_change_set` twice (two unknown numbers): nothing
/// is applied, the capture stays `Enriched`, and the pass gives up with `BadResponse`.
#[tokio::test]
async fn parseable_but_invalid_twice_is_a_bad_response() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Task, "Call the dentist").await;
    let id = tb.save_enriched_capture("the dentist call is done").await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [{"item": 999, "status": "done", "title": null, "details": null, "price": null, "due": null}],
            "preferences": [], "word_fixes": []
        }),
    );
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [{"item": 998, "status": "done", "title": null, "details": null, "price": null, "due": null}],
            "preferences": [], "word_fixes": []
        }),
    );

    let err = QuickPass::new(tb.deps()).file(id).await.unwrap_err();

    assert!(
        matches!(err, EngineError::Model(ModelError::BadResponse(_))),
        "got {err:?}"
    );
    assert_eq!(
        tb.models.requests_for(Role::QuickPass).len(),
        2,
        "one repair attempt"
    );
    assert_eq!(tb.load(id).await.status, CaptureStatus::Enriched);
    let items = tb
        .store
        .list_items(&ItemQuery {
            include_closed: true,
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(
        items
            .iter()
            .find(|item| item.title == "Call the dentist")
            .expect("the task exists")
            .status,
        ItemStatus::Open,
        "nothing was applied"
    );
    let runs = tb
        .store
        .recent_runs(Some(RunKind::Filing), 10)
        .await
        .unwrap();
    assert!(runs.is_empty(), "no filing run was recorded");
}

/// A question only: no run, and the summary carries the question.
#[tokio::test]
async fn question_only_files_nothing() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "question", "question": "What time does the dentist open?",
            "items": [], "people": [], "projects": [], "updates": [],
            "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture("what time does the dentist open?")
        .await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    assert!(outcome.run.is_none(), "an empty change set is not applied");
    assert_eq!(outcome.summary.intent, Intent::Question);
    assert_eq!(
        outcome.summary.question.as_deref(),
        Some("What time does the dentist open?")
    );
    assert_eq!(tb.load(id).await.status, CaptureStatus::Filed);
    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    assert!(items.is_empty());
}

/// Preferences and word fixes are stored, and the outcome says what was learned.
#[tokio::test]
async fn preferences_and_word_fixes_are_stored() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [],
            "preferences": ["Trip ideas are intentions in the project Trips"],
            "word_fixes": [{"heard": "kubernetis", "right": "Kubernetes"}]
        }),
    );
    let earlier = tb.save_enriched_capture("a voice note").await;
    tb.add_transcript(earlier, "meet Kubernetis at the rack")
        .await;
    let id = tb
        .save_enriched_capture(
            "by the way, trip ideas are intentions in the project Trips, and it's Kubernetes not Kubernetis",
        )
        .await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    assert_eq!(
        outcome.learned,
        vec!["Trip ideas are intentions in the project Trips".to_string()]
    );
    assert_eq!(
        outcome.word_fixes,
        vec![("kubernetis".to_string(), "Kubernetes".to_string())]
    );
    let prefs = tb.store.active_preferences().await.unwrap();
    assert_eq!(prefs.len(), 1);
    assert_eq!(
        prefs[0].capture,
        Some(id),
        "the preference names its source"
    );
    let vocab = tb.store.vocabulary().await.unwrap();
    assert_eq!(
        vocab,
        vec![VocabularyEntry {
            heard: "kubernetis".to_string(),
            right: "Kubernetes".to_string(),
        }]
    );
}

/// The prompt snapshot, and the request's system text pointing at NUMBERED ITEMS
/// with the vocabulary line in the user part.
#[tokio::test]
async fn the_prompt_snapshot_and_the_request() {
    let tb = Testbed::new();
    tb.store
        .add_vocabulary(
            &VocabularyEntry {
                heard: "kubernetis".into(),
                right: "Kubernetes".into(),
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "chitchat", "question": null, "items": [], "people": [], "projects": [],
            "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb.save_enriched_capture("hey").await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let request = &tb.models.requests_for(Role::QuickPass)[0];
    assert!(request.json, "the call asks for JSON");
    assert_eq!(request.sensitivity, Sensitivity::Normal);
    assert!(
        request.system.contains("NUMBERED ITEMS"),
        "the rules point at the numbered list"
    );
    assert!(
        request.user.contains("kubernetis → Kubernetes"),
        "the vocabulary goes into the prompt"
    );

    // The snapshot: a fixed context rendered with the real template.
    insta::assert_snapshot!(render(&fixed_context()));

    // All ten sections are present; every empty one says "(none)".
    let empty = render(&empty_context());
    for header in [
        "NOW: ",
        "HOW IT ARRIVED: ",
        "MESSAGE:",
        "RECENT CONVERSATION:",
        "NUMBERED ITEMS",
        "WAITING ON",
        "KNOWN PEOPLE:",
        "KNOWN PROJECTS:",
        "KNOWN TOPICS:",
        "NAMES OFTEN MISHEARD:",
        "USER PREFERENCES:",
    ] {
        assert!(
            empty.contains(header),
            "missing section {header:?}, got:\n{empty}"
        );
    }
    for filled in [
        "RECENT CONVERSATION:\n(none)",
        "NUMBERED ITEMS (refer to these only by their number):\n(none)",
        "WAITING ON (say which conditions this message meets, by number):\n(none)",
        "KNOWN PEOPLE: (none)",
        "KNOWN PROJECTS:\n(none)",
        "KNOWN TOPICS: (none)",
        "NAMES OFTEN MISHEARD: (none)",
        "USER PREFERENCES:\n(none)",
    ] {
        assert!(
            empty.contains(filled),
            "missing (none) for {filled:?}, got:\n{empty}"
        );
    }
    assert!(empty.contains("NOW: Wednesday 2026-12-09 10:00 (Europe/Sofia)"));
    assert!(empty.contains("HOW IT ARRIVED: typed on Discord"));
    assert!(empty.contains("MESSAGE:\nhey"));
}

/// The quick pass prompt's one-change rules: an item numbered in
/// "updates" or a verdict is never also added to "items", a replacing new item keeps
/// the stored one's unchanged dates, people, budget and project, and a stored want
/// the user now has gets the acquired verdict with its new state in "details".
#[test]
fn the_prompt_keeps_one_change_per_item_and_carries_replaced_facts() {
    let prompt = render(&fixed_context());
    assert!(
        prompt.contains("never also added to \"items\""),
        "the one-change rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("keeps everything about the stored one"),
        "the carry-over rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("goes in the verdict's \"details\""),
        "the acquired verdict carries the new state: {prompt}"
    );
}

/// A `Normal` capture whose search shows a `Sensitive` item makes the request
/// `Sensitive`.
#[tokio::test]
async fn a_sensitive_shown_item_makes_the_request_sensitive() {
    let tb = Testbed::new();
    tb.seed_item(ItemKind::Note, "Green server", Sensitivity::Sensitive)
        .await;
    tb.models.answer_json(Role::QuickPass, chitchat_reply());
    let id = tb.save_enriched_capture("the green server is down").await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let request = &tb.models.requests_for(Role::QuickPass)[0];
    assert_eq!(
        request.sensitivity,
        Sensitivity::Sensitive,
        "a shown Sensitive item pins the request"
    );
}

/// A `Sensitive` capture keeps the request `Sensitive`, whatever else is shown.
#[tokio::test]
async fn a_sensitive_capture_stays_sensitive() {
    let tb = Testbed::new();
    tb.models.answer_json(Role::QuickPass, chitchat_reply());
    let id = tb.save_capture_with("hey", Sensitivity::Sensitive).await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let request = &tb.models.requests_for(Role::QuickPass)[0];
    assert_eq!(request.sensitivity, Sensitivity::Sensitive);
}

/// An all-`Normal` context keeps the request `Normal`.
#[tokio::test]
async fn an_all_normal_context_stays_normal() {
    let tb = Testbed::new();
    tb.seed_item(ItemKind::Note, "Green server", Sensitivity::Normal)
        .await;
    tb.models.answer_json(Role::QuickPass, chitchat_reply());
    let id = tb.save_enriched_capture("the green server is down").await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let request = &tb.models.requests_for(Role::QuickPass)[0];
    assert_eq!(request.sensitivity, Sensitivity::Normal);
}

/// A Done project is still resolved by name; no duplicate is created.
#[tokio::test]
async fn a_done_project_is_resolved_not_duplicated() {
    let tb = Testbed::new();
    let car = tb.seed(ItemKind::Project, "The car").await;
    tb.set_status(car, ItemStatus::Done).await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "task", "title": "Fix the brake light", "details": null,
                "person": null, "project": "The car", "strength": null, "waiting_on": null,
                "due": null, "url": null, "price": null, "topics": ["car"]
            }],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture("the brake light on the car is out")
        .await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    let items = tb
        .store
        .list_items(&ItemQuery {
            include_closed: true,
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    let projects: Vec<_> = items
        .iter()
        .filter(|item| item.kind == ItemKind::Project)
        .collect();
    assert_eq!(
        projects.len(),
        1,
        "the Done project is reused, not duplicated"
    );
    let task = items
        .iter()
        .find(|item| item.kind == ItemKind::Task)
        .expect("the task was created");
    assert_eq!(task.project, Some(car), "the task links the Done project");
    assert!(
        !outcome
            .summary
            .created
            .iter()
            .any(|(kind, ..)| *kind == ItemKind::Project),
        "the summary does not claim a new project"
    );
}

/// The model returns a URL it was not shown (R12): the item is stored without it.
#[tokio::test]
async fn an_unshown_url_is_not_stored() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "note", "title": "A link", "details": null, "person": null,
                "project": null, "strength": null, "waiting_on": null, "due": null,
                "url": "https://bad.example/nope", "price": null, "topics": []
            }],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb.save_enriched_capture("look at this").await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    let note = items
        .iter()
        .find(|item| item.kind == ItemKind::Note)
        .expect("the note was created");
    assert_eq!(note.url, None, "the unshown URL was dropped");
    assert_eq!(outcome.summary.warnings.len(), 1, "the receipt says why");
}

/// A title with quotes in it survives the numbered list: the summary shows the
/// full title, not the part before the second quote.
#[tokio::test]
async fn a_title_with_quotes_survives_the_numbered_list() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Task, "Buy 27\" monitor").await;
    let id = tb
        .save_enriched_capture("the 27 monitor purchase is done")
        .await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [{"item": 1, "status": "done", "title": null, "details": null, "price": null, "due": null}],
            "preferences": [], "word_fixes": []
        }),
    );

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    assert_eq!(
        outcome.summary.closed,
        vec!["Buy 27\" monitor → done".to_string()],
        "the full title, not the part before the second quote"
    );
}

/// A 1000-char preference is refused, not stored (it would go into every later
/// prompt).
#[tokio::test]
async fn an_over_long_preference_is_not_stored() {
    let tb = Testbed::new();
    let long = "rule ".repeat(200); // 1000 chars, over the 300 cap
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [], "preferences": [long], "word_fixes": []
        }),
    );
    let id = tb.save_enriched_capture("remember this").await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    assert!(outcome.learned.is_empty(), "the preference was refused");
    assert!(
        tb.store.active_preferences().await.unwrap().is_empty(),
        "nothing was stored"
    );
}

/// The assembled context shows the WAITING ON section with the waiting
/// item under its own number: it is in NUMBERED ITEMS as 1, so the wait keeps 1.
#[tokio::test]
async fn the_waiting_on_section_shows_open_waiting_items() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Intention, "New lens");
    draft.waiting_on = Some("money / bonus".to_string());
    tb.seed_draft(draft).await;
    tb.models.answer_json(Role::QuickPass, chitchat_reply());
    let id = tb.save_enriched_capture("hey").await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let request = &tb.models.requests_for(Role::QuickPass)[0];
    assert!(
        request
            .user
            .contains("WAITING ON (say which conditions this message meets, by number):"),
        "the section is there, got:\n{}",
        request.user
    );
    assert!(
        request
            .user
            .contains("[1] \"New lens\" waits on: money / bonus"),
        "the waiting item keeps its item number, got:\n{}",
        request.user
    );
}

/// One waiting task that is also in NUMBERED ITEMS keeps that number, and a waiting
/// item past the open list's 25-item cap continues after the last item number
/// without gaps — one item, one number (rule R12).
#[tokio::test]
async fn a_waiting_item_already_numbered_keeps_its_number() {
    let tb = Testbed::new();
    // "New lens" waits, an hour later "Ski helmet" waits, then 24 filler tasks an
    // hour apart: the open list (25, newest first) carries the fillers and "Ski
    // helmet"; "New lens" sits past the cap, so it is not in NUMBERED ITEMS.
    let mut lens = ItemDraft::new(ItemKind::Task, "New lens");
    lens.waiting_on = Some("money".to_string());
    tb.seed_draft(lens).await;
    tb.clock.advance(SignedDuration::from_hours(1));
    let mut helmet = ItemDraft::new(ItemKind::Task, "Ski helmet");
    helmet.waiting_on = Some("a bonus".to_string());
    tb.seed_draft(helmet).await;
    for n in 0..24 {
        tb.clock.advance(SignedDuration::from_hours(1));
        tb.seed(ItemKind::Task, &format!("Filler {n}")).await;
    }
    tb.models.answer_json(Role::QuickPass, chitchat_reply());
    let id = tb.save_enriched_capture("hey").await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let request = &tb.models.requests_for(Role::QuickPass)[0];
    assert!(
        request.user.contains("[25] task \"Ski helmet\""),
        "the numbered line, got:\n{}",
        request.user
    );
    assert!(
        request
            .user
            .contains("[25] \"Ski helmet\" waits on: a bonus"),
        "the waiting item keeps its own number, got:\n{}",
        request.user
    );
    assert!(
        request.user.contains("[26] \"New lens\" waits on: money"),
        "the waiting item past the cap continues after the last number, got:\n{}",
        request.user
    );
    assert!(
        !request.user.contains("[26] task \"New lens\""),
        "\"New lens\" is past the open cap, so it carries no item number"
    );
}

/// The conditions already in use come from the store's
/// grouped query — the count covers every live item, not just the 30-item waiting
/// slice the list shows.
#[tokio::test]
async fn the_waiting_values_count_every_live_item() {
    let tb = Testbed::new();
    for n in 0..35 {
        let mut draft = ItemDraft::new(ItemKind::Intention, format!("Want {n}"));
        draft.waiting_on = Some("money".to_string());
        tb.seed_draft(draft).await;
    }
    tb.models.answer_json(Role::QuickPass, chitchat_reply());
    let id = tb.save_enriched_capture("hey").await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let request = &tb.models.requests_for(Role::QuickPass)[0];
    assert!(
        request.user.contains("money (35)"),
        "the count covers all 35 waiting items, got:\n{}",
        request.user
    );
}

/// A `Sensitive` waiting item makes the request `Sensitive`, even
/// for a `Normal` capture.
#[tokio::test]
async fn a_sensitive_waiting_item_makes_the_request_sensitive() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Intention, "New lens");
    draft.waiting_on = Some("money".to_string());
    draft.sensitivity = Sensitivity::Sensitive;
    tb.seed_draft(draft).await;
    tb.models.answer_json(Role::QuickPass, chitchat_reply());
    let id = tb.save_enriched_capture("hey").await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let request = &tb.models.requests_for(Role::QuickPass)[0];
    assert_eq!(
        request.sensitivity,
        Sensitivity::Sensitive,
        "a shown Sensitive waiting item pins the request"
    );
}

/// "my bonus comes next week" meets the waiting condition of "New lens":
/// The change log records `waiting met`, the met clears the item's condition
/// (undoable), and the receipt asks whether the item is
/// still wanted.
#[tokio::test]
async fn a_met_waiting_on_is_recorded_and_received() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Intention, "New lens");
    draft.waiting_on = Some("money / bonus".to_string());
    let waiting = tb.seed_draft(draft).await;
    let id = tb.save_enriched_capture("my bonus comes next week").await;
    // The only item in the store is the waiting intention, so it carries number 1
    // in NUMBERED ITEMS — and the WAITING ON entry keeps that number.
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [], "met": [1], "preferences": [], "word_fixes": []
        }),
    );

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    assert_eq!(
        outcome.summary.met,
        vec![MetWaiting {
            title: "New lens".to_string(),
            waiting_on: "money / bonus".to_string(),
        }]
    );
    // The change log remembers the meeting.
    let run = outcome.run.as_ref().expect("the record was applied");
    let changes = tb.store.run_changes(run.run).await.unwrap();
    let reasons: Vec<&str> = changes.iter().map(|change| change.op.reason()).collect();
    assert!(
        reasons.contains(&"waiting met: money / bonus"),
        "the change log carries the reason, got {reasons:?}"
    );
    // The met clears the condition (a met wait is no
    // longer waiting); the change log keeps the old condition as the before-image.
    let item = tb.store.item(waiting).await.unwrap().unwrap();
    assert_eq!(item.waiting_on, None, "the met cleared the condition");
    assert!(!item.dormant);
    // /undo of the filing run restores the condition.
    Undoer::new(tb.deps())
        .undo(UndoTarget::Run(run.run))
        .await
        .unwrap();
    let item = tb.store.item(waiting).await.unwrap().unwrap();
    assert_eq!(
        item.waiting_on.as_deref(),
        Some("money / bonus"),
        "undo restores the condition"
    );
    // The receipt asks whether the item is still wanted.
    let capture = tb.load(id).await;
    let tz = TimeZone::get("Europe/Sofia").unwrap();
    let text = receipt::receipt_text(&capture, &outcome, &[], tb.clock.now(), &tz);
    assert!(
        text.contains("↺ **New lens** was waiting on money / bonus — still want it?"),
        "got:\n{text}"
    );
}

/// A "met" number that is a listed item but not a waiting item gets one
/// repair request; the corrected answer is applied.
#[tokio::test]
async fn a_met_number_that_is_not_a_waiting_item_is_repaired() {
    let tb = Testbed::new();
    // The intention is seeded first, then the clock moves an hour, then the task:
    // the task is the newer of the two open items, so it carries number 1 and the
    // waiting intention number 2.
    let mut draft = ItemDraft::new(ItemKind::Intention, "New lens");
    draft.waiting_on = Some("money".to_string());
    tb.seed_draft(draft).await;
    tb.clock.advance(SignedDuration::from_hours(1));
    tb.seed(ItemKind::Task, "Call the dentist").await;
    let id = tb.save_enriched_capture("the bonus is here").await;
    // Both items are numbered, only the intention waits: "met" must name its WAITING
    // ON number, which is the item's own number here.
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [], "met": [1], "preferences": [], "word_fixes": []
        }),
    );
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [], "met": [2], "preferences": [], "word_fixes": []
        }),
    );

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    let requests = tb.models.requests_for(Role::QuickPass);
    assert_eq!(requests.len(), 2, "one repair attempt");
    assert!(
        requests[1]
            .user
            .contains("item number 1 is not a waiting item"),
        "the repair explains itself, got:\n{}",
        requests[1].user
    );
    assert_eq!(outcome.summary.met.len(), 1);
    assert_eq!(outcome.summary.met[0].title, "New lens");
}

/// "met" with unknown numbers twice is a `BadResponse`; nothing is applied
/// and the capture stays `Enriched` (existing behaviour, R13).
#[tokio::test]
async fn bad_met_numbers_twice_apply_nothing() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Intention, "New lens");
    draft.waiting_on = Some("money".to_string());
    let waiting = tb.seed_draft(draft).await;
    let id = tb.save_enriched_capture("the bonus is here").await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [], "met": [99], "preferences": [], "word_fixes": []
        }),
    );
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [], "met": [98], "preferences": [], "word_fixes": []
        }),
    );

    let err = QuickPass::new(tb.deps()).file(id).await.unwrap_err();

    assert!(
        matches!(err, EngineError::Model(ModelError::BadResponse(_))),
        "got {err:?}"
    );
    assert_eq!(tb.load(id).await.status, CaptureStatus::Enriched);
    let item = tb.store.item(waiting).await.unwrap().unwrap();
    assert_eq!(item.waiting_on.as_deref(), Some("money"), "untouched");
    let runs = tb
        .store
        .recent_runs(Some(RunKind::Filing), 10)
        .await
        .unwrap();
    assert!(runs.is_empty(), "no filing run was recorded");
}

/// A recorded decision isn't overridden by a later change without a
/// reason — the rule is in the quick pass prompt, checked here with the real template.
#[test]
fn the_prompt_keeps_a_decision_with_its_reason() {
    let prompt = render(&fixed_context());
    assert!(
        prompt.contains("isn't overridden by a later change without a reason"),
        "the decisions rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("keeps the original reason in the corrected"),
        "the reason survives a change: {prompt}"
    );
    assert!(
        prompt.contains("keep the decision open"),
        "a reason-less change does not close a decision: {prompt}"
    );
}

/// "for now / until I have money" is waiting, not dropped — the rule is
/// in the prompt, checked here with the real template.
#[test]
fn the_prompt_treats_for_now_as_waiting_not_dropped() {
    let prompt = render(&fixed_context());
    assert!(
        prompt.contains("PAUSING IS NOT DROPPING"),
        "the pausing rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("strength \"someday\" and \"waiting_on\" set"),
        "a new thing given up for now is a someday intention with a condition: {prompt}"
    );
    assert!(
        prompt.contains("Status \"dropped\" belongs only to"),
        "dropped stays for what is no longer wanted at all: {prompt}"
    );
    assert!(
        prompt.contains("\"for now\", \"maybe later\", \"when I"),
        "the pauses verdict names the phrases: {prompt}"
    );
}

/// A give-up "for now" files as a someday intention waiting on money, and the
/// item is never dropped.
#[tokio::test]
async fn giving_up_for_now_files_a_someday_intention_never_a_dropped_one() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "intention", "title": "Compact telescope",
                "details": "given up for now", "person": null, "project": null,
                "strength": "someday", "waiting_on": "money", "due": null,
                "url": null, "price": null, "topics": []
            }],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture("giving up the telescope for now, maybe later when I have money")
        .await;
    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();
    let created = outcome
        .run
        .as_ref()
        .and_then(|run| run.created(0))
        .expect("the intention was created");
    let item = tb.store.item(created).await.unwrap().unwrap();
    assert_eq!(item.strength, Some(Strength::Someday), "a someday want");
    assert_eq!(
        item.waiting_on.as_deref(),
        Some("money"),
        "waiting on money"
    );
    assert!(
        item.status.is_live(),
        "never dropped: {}",
        item.status.as_str()
    );
}

/// Owned things are not wants — the rule is in the prompt, checked here
/// with the real template.
#[test]
fn the_prompt_files_owned_things_as_notes_never_wants() {
    let prompt = render(&fixed_context());
    assert!(
        prompt.contains("OWNED THINGS ARE NOT WANTS"),
        "the owned-things rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("never an open intention"),
        "an owned thing is never an open intention: {prompt}"
    );
    assert!(
        prompt.contains("closes it as achieved"),
        "a matching want is closed as achieved: {prompt}"
    );
}

/// A reversed fact ("it never arrived") rewrites every related item's
/// text to the current truth — the related item and the project body no longer say
/// "acquired" afterwards.
#[tokio::test]
async fn a_reversed_fact_rewrites_every_related_item_to_the_current_truth() {
    let tb = Testbed::new();
    tb.seed_with_body(
        ItemKind::Note,
        "LG laptop",
        "acquired the LG laptop from the office",
    )
    .await;
    tb.seed_with_body(
        ItemKind::Project,
        "The laptop",
        "acquired a laptop for work",
    )
    .await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [], "people": [],
            "projects": [{
                "name": "The laptop",
                "summary": "the LG never arrived; looking for a replacement"
            }],
            "updates": [{
                "item": 1, "status": null, "title": null,
                "details": "the LG never arrived", "price": null, "due": null
            }],
            "verdicts": [
                {
                    "item": 1, "verdict": "changes", "details": "the LG never arrived",
                    "price": null, "url": null
                },
                {
                    "item": 2, "verdict": "unrelated", "details": null,
                    "price": null, "url": null
                }
            ],
            "met": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb.save_enriched_capture("the LG never arrived").await;
    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let items = tb
        .store
        .list_items(&letopis_core::ports::ItemQuery::default())
        .await
        .unwrap();
    let note = items
        .iter()
        .find(|item| item.title == "LG laptop")
        .expect("the note is still there");
    assert!(
        !note.body.contains("acquired"),
        "the related item says the current truth: {}",
        note.body
    );
    assert_eq!(note.body, "the LG never arrived");
    let project = items
        .iter()
        .find(|item| item.title == "The laptop")
        .expect("the project is still there");
    assert!(
        !project.body.contains("acquired"),
        "the project body says the current truth: {}",
        project.body
    );
    assert_eq!(
        project.body,
        "the LG never arrived; looking for a replacement"
    );
}

/// The model's own `both` with Bayun's question still resumes it: the
/// scripted reply answers the question, so the intent is `both` and the question is carried
/// verbatim.
#[tokio::test]
async fn answering_bayuns_own_question_resumes_it() {
    let tb = Testbed::new();
    tb.store
        .add_turn(&Turn {
            id: TurnId::new(),
            channel: "dm".to_string(),
            speaker: Speaker::Bayun,
            text: "What GPU and VRAM?".to_string(),
            capture: None,
            sensitivity: Default::default(),
            at: tb.clock.now(),
        })
        .await
        .unwrap();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "both", "question": "What GPU and VRAM?",
            "items": [{
                "kind": "note", "title": "Main PC specs", "details": "RTX 4070 12GB",
                "person": null, "project": null, "strength": null, "waiting_on": null,
                "due": null, "url": null, "price": null, "topics": []
            }],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb.save_enriched_capture("rtx 4070 12gb").await;
    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();
    assert_eq!(outcome.summary.intent, Intent::Both, "the question resumes");
    assert_eq!(
        outcome.summary.question.as_deref(),
        Some("What GPU and VRAM?"),
        "the earlier question, verbatim"
    );
    assert_eq!(
        outcome.summary.created.len(),
        1,
        "the specs are still filed"
    );
}

/// An unrelated capture right after a resumable Bayun question does not
/// resume it: the model's intent is trusted as it came — `capture` with no question,
/// nothing answered.
#[tokio::test]
async fn an_unrelated_capture_after_a_bayun_question_does_not_resume_it() {
    let tb = Testbed::new();
    tb.store
        .add_turn(&Turn {
            id: TurnId::new(),
            channel: "dm".to_string(),
            speaker: Speaker::Bayun,
            text: "What kitchen issue did you mean?".to_string(),
            capture: None,
            sensitivity: Default::default(),
            at: tb.clock.now(),
        })
        .await
        .unwrap();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "note", "title": "Soldering ramble", "details": "about the iron",
                "person": null, "project": null, "strength": null, "waiting_on": null,
                "due": null, "url": null, "price": null, "topics": []
            }],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb.save_enriched_capture("the soldering ramble").await;
    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();
    assert_eq!(
        outcome.summary.intent,
        Intent::Capture,
        "the unrelated capture keeps its intent"
    );
    assert_eq!(
        outcome.summary.question, None,
        "the question is left, not re-run"
    );
    assert_eq!(
        outcome.summary.created.len(),
        1,
        "the items are still filed"
    );
}

/// An old Bayun question is not resumable context — past the
/// 30-minute window the context carries no question, so the model sees none to answer.
#[tokio::test]
async fn an_old_bayun_question_is_not_resumed() {
    let tb = Testbed::new();
    tb.store
        .add_turn(&Turn {
            id: TurnId::new(),
            channel: "dm".to_string(),
            speaker: Speaker::Bayun,
            text: "Want me to add it?".to_string(),
            capture: None,
            sensitivity: Default::default(),
            at: tb.clock.now(),
        })
        .await
        .unwrap();
    // Forty minutes on — past the 30-minute resume window.
    tb.clock.advance(SignedDuration::from_mins(40));
    let id = tb.save_enriched_capture("the unrelated thing").await;
    let ctx = context::assemble(&tb.deps(), &tb.load(id).await)
        .await
        .unwrap();
    assert_eq!(
        ctx.last_bayun_question, None,
        "the stale question is not resumable context"
    );
}

/// An assistant's question is a line of its own kind: it reads `assistant: …` in the recent
/// conversation and never counts as Bayun's question to resume.
#[tokio::test]
async fn an_assistant_question_is_not_bayuns_question() {
    let tb = Testbed::new();
    tb.store
        .add_turn(&Turn {
            id: TurnId::new(),
            channel: "dm".to_string(),
            speaker: Speaker::Assistant,
            text: "Want me to add it?".to_string(),
            capture: None,
            sensitivity: Default::default(),
            at: tb.clock.now(),
        })
        .await
        .unwrap();
    let id = tb.save_enriched_capture("yes").await;
    let ctx = context::assemble(&tb.deps(), &tb.load(id).await)
        .await
        .unwrap();
    assert_eq!(ctx.recent, ["assistant: Want me to add it?"]);
    assert_eq!(ctx.last_bayun_question, None, "no Bayun resume");
}

/// Two captures in a row — only the first is right after Bayun's question,
/// so only its context carries the resumable question: the first sees it, the second
/// arrives after another capture since that turn and sees none.
#[tokio::test]
async fn only_the_first_of_two_captures_sees_bayuns_question() {
    let tb = Testbed::new();
    tb.store
        .add_turn(&Turn {
            id: TurnId::new(),
            channel: "dm".to_string(),
            speaker: Speaker::Bayun,
            text: "Want me to add it?".to_string(),
            capture: None,
            sensitivity: Default::default(),
            at: tb.clock.now(),
        })
        .await
        .unwrap();
    // The first capture, right after the question: its context sees the question.
    let first = tb.save_enriched_capture("the first thing").await;
    let first_ctx = context::assemble(&tb.deps(), &tb.load(first).await)
        .await
        .unwrap();
    assert_eq!(
        first_ctx.last_bayun_question.as_deref(),
        Some("Want me to add it?"),
        "the first capture sees the question"
    );
    // The second capture: another capture arrived since the turn, so it does not.
    let second = tb.save_enriched_capture("the second thing").await;
    let second_ctx = context::assemble(&tb.deps(), &tb.load(second).await)
        .await
        .unwrap();
    assert_eq!(
        second_ctx.last_bayun_question, None,
        "the second capture sees no question"
    );
}

/// The resumable question is the last sentence of the turn, not the whole
/// turn ("I found the GPU. Want me to add it?" → "Want me to add it?").
#[tokio::test]
async fn the_resumed_question_is_the_last_sentence() {
    let tb = Testbed::new();
    tb.store
        .add_turn(&Turn {
            id: TurnId::new(),
            channel: "dm".to_string(),
            speaker: Speaker::Bayun,
            text: "I found the GPU at a good price. Want me to add it?".to_string(),
            capture: None,
            sensitivity: Default::default(),
            at: tb.clock.now(),
        })
        .await
        .unwrap();
    let id = tb.save_enriched_capture("rtx 4070").await;
    let ctx = context::assemble(&tb.deps(), &tb.load(id).await)
        .await
        .unwrap();
    assert_eq!(
        ctx.last_bayun_question.as_deref(),
        Some("Want me to add it?"),
        "only the last question sentence resumes"
    );
}

/// The rule is in the prompt too — the model is told to answer a
/// question Bayun just asked only when the message really answers it, and never to make a
/// question up.
#[test]
fn the_prompt_resumes_bayuns_own_question() {
    let prompt = render(&fixed_context());
    assert!(
        prompt.contains("intent is \"both\" and \"question\" is that earlier question verbatim"),
        "the resume rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("always in the answer's context"),
        "the filed items ride the answer: {prompt}"
    );
    assert!(
        prompt.contains("is NOT an answer"),
        "an unrelated capture is not an answer: {prompt}"
    );
    assert!(
        prompt.contains("never make one up from a preference, an item or an earlier turn"),
        "the question is never invented: {prompt}"
    );
}

/// Update, don't split — the rule is in the prompt.
#[test]
fn the_prompt_updates_follow_ups_instead_of_splitting() {
    let prompt = render(&fixed_context());
    assert!(
        prompt.contains("Follow-up details or a link for an item"),
        "the update-don't-split rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("never a new item for it"),
        "follow-ups never split into new items: {prompt}"
    );
}

/// 4 wants, then 4 links — the links update the wants by their verdict
/// urls: 4 updates, 0 new items.
#[tokio::test]
async fn four_wants_then_four_links_update_them_not_split() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [
                {"kind": "intention", "title": "Raid enclosure", "details": null,
                 "person": null, "project": null, "strength": null, "waiting_on": null,
                 "due": null, "url": null, "price": null, "topics": []},
                {"kind": "intention", "title": "New lens", "details": null,
                 "person": null, "project": null, "strength": null, "waiting_on": null,
                 "due": null, "url": null, "price": null, "topics": []},
                {"kind": "intention", "title": "Compact telescope", "details": null,
                 "person": null, "project": null, "strength": null, "waiting_on": null,
                 "due": null, "url": null, "price": null, "topics": []},
                {"kind": "intention", "title": "Shelf", "details": null,
                 "person": null, "project": null, "strength": null, "waiting_on": null,
                 "due": null, "url": null, "price": null, "topics": []}
            ],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    let first = tb
        .save_enriched_capture(
            "I want a raid enclosure, a new lens, a compact telescope and a shelf",
        )
        .await;
    QuickPass::new(tb.deps()).file(first).await.unwrap();

    let links = [
        "https://shop.example/raid-enclosure",
        "https://shop.example/lens",
        "https://shop.example/telescope",
        "https://shop.example/shelf",
    ];
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [], "people": [], "projects": [], "updates": [],
            "verdicts": [
                {"item": 1, "verdict": "changes", "details": null, "price": null, "url": links[0]},
                {"item": 2, "verdict": "changes", "details": null, "price": null, "url": links[1]},
                {"item": 3, "verdict": "changes", "details": null, "price": null, "url": links[2]},
                {"item": 4, "verdict": "changes", "details": null, "price": null, "url": links[3]}
            ],
            "met": [], "preferences": [], "word_fixes": []
        }),
    );
    let second = tb
        .save_enriched_capture(&format!(
            "open each one and add the info: raid enclosure {}, new lens {}, compact telescope {}, shelf {}",
            links[0], links[1], links[2], links[3]
        ))
        .await;
    let outcome = QuickPass::new(tb.deps()).file(second).await.unwrap();

    assert!(
        outcome.summary.created.is_empty(),
        "no new items: {:?}",
        outcome.summary.created
    );
    assert_eq!(
        outcome.summary.updated.len(),
        4,
        "four updates: {:?}",
        outcome.summary.updated
    );
    // Every want carries one of the links. Which number got which link is the
    // model's doing; the set of stored links is what the test holds.
    let items = tb
        .store
        .list_items(&letopis_core::ports::ItemQuery::default())
        .await
        .unwrap();
    let mut urls: Vec<String> = items.iter().filter_map(|item| item.url.clone()).collect();
    urls.sort();
    let mut expected: Vec<String> = links.iter().map(|s| s.to_string()).collect();
    expected.sort();
    assert_eq!(urls, expected, "the links landed on the wants");
}

/// A word fix is only for the user correcting an earlier message — the rule is in the
/// prompt, and the old "needs no not X" rule is gone.
#[test]
fn the_prompt_limits_word_fixes_to_corrections_of_earlier_messages() {
    let prompt = render(&fixed_context());
    assert!(
        prompt.contains("correcting how an EARLIER message was heard or written"),
        "the earlier-message rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("never fix a word in the\n  current voice message on your own guess"),
        "the no-guess rule is in the prompt: {prompt}"
    );
    assert!(
        !prompt.contains("needs no \"not X\""),
        "the old rule is gone: {prompt}"
    );
}

/// A correction stated without "not X" ("Qwen 4 35B and Qwen 3.8" right
/// after a transcript said "QN4") is stored as a word fix and nothing else — no note,
/// no item.
#[tokio::test]
async fn a_correction_without_not_x_stores_a_word_fix_and_nothing_else() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [], "preferences": [],
            "word_fixes": [{ "heard": "QN4", "right": "Qwen 4" }]
        }),
    );
    let earlier = tb.save_enriched_capture("a voice note").await;
    tb.add_transcript(earlier, "the QN4 release is out").await;
    let id = tb
        .save_capture_with("actually it's Qwen 4 35B and Qwen 3.8", Sensitivity::Normal)
        .await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    assert_eq!(
        outcome.word_fixes,
        vec![("QN4".to_string(), "Qwen 4".to_string())],
        "the fix is stored"
    );
    assert!(
        outcome.summary.created.is_empty(),
        "nothing else is filed: {:?}",
        outcome.summary.created
    );
    assert!(
        outcome.run.is_none(),
        "a word fix alone is not a filing run"
    );
    let vocab = tb
        .store
        .vocabulary()
        .await
        .unwrap()
        .into_iter()
        .filter(|entry| entry.heard == "QN4")
        .collect::<Vec<_>>();
    assert_eq!(
        vocab,
        vec![VocabularyEntry {
            heard: "QN4".to_string(),
            right: "Qwen 4".to_string(),
        }],
        "the fix is in the vocabulary"
    );
}

/// Tentative thoughts are not rules, and two requests get both handled —
/// the rules are in the prompt.
#[test]
fn the_prompt_keeps_tentative_thoughts_out_of_preferences() {
    let prompt = render(&fixed_context());
    assert!(
        prompt.contains("TENTATIVE THOUGHTS ARE NOT RULES"),
        "the tentative-thoughts rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("notes, never rules"),
        "tentative thoughts are notes: {prompt}"
    );
    assert!(
        prompt.contains("TWO REQUESTS"),
        "the two-requests rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("Never handle only the second one"),
        "both requests are handled: {prompt}"
    );
}

/// A tentative thought is filed as a note (never a learned rule), and a
/// message with two requests gets both handled.
#[tokio::test]
async fn tentative_thoughts_are_notes_and_both_requests_are_handled() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [
                {"kind": "task", "title": "Call the dentist", "details": null,
                 "person": null, "project": null, "strength": null, "waiting_on": null,
                 "due": null, "url": null, "price": null, "topics": []},
                {"kind": "note", "title": "Thinking about a tattoo",
                 "details": "maybe a small one; not decided", "person": null, "project": null,
                 "strength": null, "waiting_on": null, "due": null, "url": null,
                 "price": null, "topics": []}
            ],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture(
            "add a task to call the dentist; and I'm thinking about getting a tattoo, maybe",
        )
        .await;
    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    assert_eq!(
        outcome.summary.created.len(),
        2,
        "both requests are handled: {:?}",
        outcome.summary.created
    );
    assert!(
        outcome.learned.is_empty(),
        "a tentative thought is not a rule: {:?}",
        outcome.learned
    );
    let prefs = tb.store.active_preferences().await.unwrap();
    assert!(prefs.is_empty(), "no preference was learned");
    let note = tb
        .store
        .list_items(&letopis_core::ports::ItemQuery::default())
        .await
        .unwrap()
        .into_iter()
        .find(|item| item.title == "Thinking about a tattoo")
        .expect("the thought is filed as a note");
    assert_eq!(note.kind, ItemKind::Note);
}

/// A failed fetch is never an item's details — the rule is in the prompt.
#[test]
fn the_prompt_never_files_a_fetch_error_as_details() {
    let prompt = render(&fixed_context());
    assert!(
        prompt.contains("a failed fetch (404, 429,"),
        "the fetch-error rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("never becomes an item's title, details or price"),
        "errors never overwrite details: {prompt}"
    );
}

/// A price is always written with its currency — the rule is in the
/// prompt, so every place a price is rendered shows the currency too.
#[test]
fn the_prompt_writes_prices_with_their_currency() {
    let prompt = render(&fixed_context());
    assert!(
        prompt.contains("always write a price WITH its currency"),
        "the currency rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("never a bare number"),
        "bare numbers are forbidden: {prompt}"
    );
}

/// Filing never recomputes counts or totals. The user
/// says "I have 2 dogs", then "got a new dog" — the store keeps both items exactly as
/// the model filed them ("2 dogs", "a new dog"); no item anywhere becomes "3 dogs",
/// because the engine passes the model's text through and the prompt forbids
/// recomputing.
#[tokio::test]
async fn filing_never_recomputes_a_stated_count() {
    let tb = Testbed::new();
    // First message: the user states a count; it is filed as said.
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "note", "title": "2 dogs", "details": "two dogs at home",
                "person": null, "project": null, "strength": null, "waiting_on": null,
                "due": null, "url": null, "price": null, "topics": []
            }],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    let first = tb.save_enriched_capture("I have 2 dogs").await;
    QuickPass::new(tb.deps()).file(first).await.unwrap();

    // Second message: a new dog arrives. The model files what was said — no total.
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "note", "title": "a new dog", "details": "got a new dog",
                "person": null, "project": null, "strength": null, "waiting_on": null,
                "due": null, "url": null, "price": null, "topics": []
            }],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    let second = tb.save_enriched_capture("got a new dog").await;
    QuickPass::new(tb.deps()).file(second).await.unwrap();

    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    let two_dogs = items
        .iter()
        .find(|item| item.title == "2 dogs")
        .expect("the stated count stands as said");
    assert_eq!(
        two_dogs.body, "two dogs at home",
        "the details are as filed"
    );
    assert!(
        items.iter().all(|item| item.title != "3 dogs"),
        "no recomputed total exists: {:?}",
        items.iter().map(|item| &item.title).collect::<Vec<_>>()
    );
    assert!(
        items
            .iter()
            .all(|item| !item.body.contains("3 dogs") && !item.title.contains("3")),
        "no recomputed count anywhere: {:?}",
        items.iter().map(|item| &item.title).collect::<Vec<_>>()
    );
    let new_dog = items
        .iter()
        .find(|item| item.title == "a new dog")
        .expect("the new dog is filed");
    assert_eq!(new_dog.body, "got a new dog", "as the model said it");
}

/// The prompt carries the rule — filing never recomputes counts or
/// totals.
#[test]
fn the_prompt_never_calculates() {
    let prompt = render(&fixed_context());
    assert!(
        prompt.contains("NEVER CALCULATE"),
        "the rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("never recomputes counts or totals"),
        "counts are never recomputed: {prompt}"
    );
}

/// The quick-pass rules the filing is held to: match a mention to a
/// shown item and update it, rename a known person, and file orders/purchases as items.
#[test]
fn the_prompt_carries_the_mention_and_purchase_rules() {
    let prompt = render(&fixed_context());
    assert!(
        prompt.contains("MENTIONS (below) group each thing"),
        "the mentions rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("update that item; create only when none matches"),
        "match-then-update is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("A new name for a known person is a rename"),
        "the rename rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("ORDERS AND PURCHASES ARE ITEMS"),
        "the orders/purchases rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("Not a second item")
            && prompt.contains(
                "Updating a project body alone is not enough when the message names the things."
            ),
        "the purchase-items rule is in the prompt: {prompt}"
    );
}

/// A filing with an attached document puts the document's gist in the project details.
#[tokio::test]
async fn filing_uses_document_gist_in_project_details() {
    let tb = Testbed::new();
    let id = tb
        .save_enriched_capture(
            "I need to finish a basic version of kavl.zz before the summer season so I can launch it.",
        )
        .await;
    let mut enrichment = tb.load(id).await.enrichment;
    enrichment.documents = vec![letopis_core::capture::DocumentText {
        name: Some("README.md".to_string()),
        mime: "text/markdown".to_string(),
        text: "# kavl.zz\nA web app for finding ferries in Bulgaria. Shows ferry info, photos and weather.".to_string(),
        sha256: String::new(),
    }];
    tb.store.set_enrichment(id, &enrichment).await.unwrap();

    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture",
            "question": null,
            "items": [],
            "people": [],
            "projects": [{
                "name": "kavl.zz",
                "summary": "A web app for finding ferries in Bulgaria, with ferry info, photos and weather. Finish a basic version before summer to launch it."
            }],
            "updates": [],
            "preferences": [],
            "word_fixes": []
        }),
    );
    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();
    assert!(outcome.run.is_some());

    // The model saw the document text.
    let request = &tb.models.requests_for(Role::QuickPass)[0];
    assert!(
        request.user.contains("[file README.md]"),
        "{}",
        request.user
    );
    assert!(
        request.user.contains("ferries in Bulgaria"),
        "{}",
        request.user
    );

    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    let project = items
        .iter()
        .find(|item| item.kind == ItemKind::Project && item.title == "kavl.zz")
        .expect("project was created");
    assert!(
        project.body.contains("ferries in Bulgaria"),
        "{}",
        project.body
    );
    assert!(project.body.contains("launch"), "{}", project.body);
}

/// A typed typo does not become a word fix and produces no "fixed word" receipt line.
#[tokio::test]
async fn typed_typo_does_not_learn_word_fix() {
    let tb = Testbed::new();
    let id = tb
        .save_enriched_capture("I need to finish kavl.zz before the summer seasion")
        .await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture",
            "question": null,
            "items": [],
            "people": [],
            "projects": [],
            "updates": [],
            "preferences": [],
            "word_fixes": [{"heard": "seasion", "right": "season"}]
        }),
    );
    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();
    assert!(outcome.word_fixes.is_empty(), "{:?}", outcome.word_fixes);

    let capture = tb.load(id).await;
    let text = receipt::receipt_text(
        &capture,
        &outcome,
        &[],
        tb.clock.now(),
        &tb.clock.time_zone(),
    );
    assert!(!text.contains("fixed word"), "{text}");
}

/// A voice correction of an earlier voice note learns a word fix and the receipt shows the
/// original pair.
#[tokio::test]
async fn voice_transcript_mishearing_learns_word_fix() {
    let tb = Testbed::new();
    let earlier = tb.save_enriched_capture("a voice note").await;
    tb.add_transcript(
        earlier,
        "I need to finish kavl.zz before the summer seasion",
    )
    .await;
    let id = tb.save_enriched_capture("").await;
    tb.add_transcript(id, "it is season, not seasion").await;

    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture",
            "question": null,
            "items": [],
            "people": [],
            "projects": [],
            "updates": [],
            "preferences": [],
            "word_fixes": [{"heard": "seasion", "right": "season"}]
        }),
    );
    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();
    assert_eq!(
        outcome.word_fixes,
        vec![("seasion".to_string(), "season".to_string())]
    );

    let capture = tb.load(id).await;
    let text = receipt::receipt_text(
        &capture,
        &outcome,
        &[],
        tb.clock.now(),
        &tb.clock.time_zone(),
    );
    assert!(text.contains("fixed word: seasion → season"), "{text}");
    assert!(!text.contains("fixed word: season → season"), "{text}");
}

/// A long attached document does not take over search: the existing project is still surfaced.
#[tokio::test]
async fn long_document_does_not_take_over_search() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Project, "kavl.zz").await;
    let id = tb.save_enriched_capture("update about kavl.zz").await;
    let mut enrichment = tb.load(id).await.enrichment;
    enrichment.documents = vec![letopis_core::capture::DocumentText {
        name: Some("README.md".to_string()),
        mime: "text/markdown".to_string(),
        text: "unrelated filler ".repeat(5000),
        sha256: String::new(),
    }];
    tb.store.set_enrichment(id, &enrichment).await.unwrap();

    tb.models.answer_json(Role::QuickPass, chitchat_reply());
    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let request = &tb.models.requests_for(Role::QuickPass)[0];
    assert!(request.user.contains("kavl.zz"), "{}", request.user);
    // The long document text should not be the search driver; but the document is still
    // shown to the model in the message (filing prompt keeps documents).
    assert!(
        request.user.contains("[file README.md]"),
        "{}",
        request.user
    );
}

/// Files `text` over a hooked store that counts `recent_captures` calls, with one
/// earlier capture whose transcript says `earlier_said`; returns how many times the
/// store was asked for recent captures.
async fn file_counting_recent(
    tb: &Testbed,
    earlier_said: &str,
    text: &str,
    word_fixes: Value,
) -> usize {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let mut deps = tb.deps();
    deps.store = Arc::new(HookedStore::new(tb.store.clone(), move |name| {
        if name == "recent_captures" {
            counter.fetch_add(1, Ordering::SeqCst);
        }
        Hook::Pass
    }));
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [], "preferences": [], "word_fixes": word_fixes
        }),
    );
    let earlier = tb.save_enriched_capture("a voice message").await;
    tb.add_transcript(earlier, earlier_said).await;
    let id = tb.save_enriched_capture(text).await;
    QuickPass::new(deps).file(id).await.unwrap();
    calls.load(Ordering::SeqCst)
}

/// An over-cap word fix reads no captures for it — the cheap checks run
/// before any scan, so the number of `recent_captures` calls equals that of the
/// same filing with no word fix (both zero). The heard word the earlier capture
/// says is 65 characters, over `WORD_FIX_CAP`: without the early cap check the
/// filing would scan (and learn) it, and the counts would differ.
#[tokio::test]
async fn an_over_cap_word_fix_reads_no_captures_for_it() {
    let long_heard = format!("kubernetis{}", "x".repeat(60));
    let with_fix = file_counting_recent(
        &Testbed::new(),
        &format!("meet {long_heard} at the rack"),
        "by the way it's Kubernetes, not Kubernetis",
        json!([{ "heard": long_heard, "right": "Kubernetes" }]),
    )
    .await;
    let without_fix = file_counting_recent(
        &Testbed::new(),
        "meet somebody at the rack",
        "by the way it's Kubernetes, not Kubernetis",
        json!([]),
    )
    .await;
    assert_eq!(
        with_fix, without_fix,
        "the over-cap fix costs no scan the no-fix filing does not make"
    );
}

/// One scan per message — two accepted fixes share the learn step's single
/// scan, so the `recent_captures` calls are the baseline (the same filing with no
/// word fix: none) plus one for learning and one per fix for applying: 3. A fix
/// refused before the scan would leave the count at the baseline; a second learn
/// read would make it 4.
#[tokio::test]
async fn two_word_fixes_share_one_scan() {
    let calls = file_counting_recent(
        &Testbed::new(),
        "meet Kubernetis at the rack and the old box",
        "by the way Kubernetes and the old boxes",
        json!([
            { "heard": "kubernetis", "right": "Kubernetes" },
            { "heard": "old box", "right": "old boxes" }
        ]),
    )
    .await;
    let baseline = file_counting_recent(
        &Testbed::new(),
        "meet somebody at the rack",
        "by the way Kubernetes and the old boxes",
        json!([]),
    )
    .await;
    assert_eq!(
        calls,
        baseline + 3,
        "baseline {baseline} plus one learn scan and two apply scans"
    );
}
