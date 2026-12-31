//! Contract: the golden set.

use super::FullStore;
use crate::fixtures::{topic, ts};
use letopis_core::change::RunKind;
use letopis_core::golden::{
    GoldenExpected, GoldenItem, GoldenKind, GoldenTurn, MAX_CAPTURE_TEXT, MAX_CONVERSATION_TURNS,
    NewGoldenCase,
};
use letopis_core::item::{ItemKind, ItemStatus, Provenance, Sensitivity, Strength};
use letopis_core::proposal::{NewProposal, ProposalKind, ProposalState};
use letopis_core::turn::{Speaker, Turn};

/// A minimal valid case with the given capture text.
fn case(capture: &str) -> NewGoldenCase {
    NewGoldenCase {
        kind: GoldenKind::Filing,
        capture_text: capture.to_string(),
        conversation: Vec::new(),
        items: Vec::new(),
        expected: vec![GoldenExpected {
            kind: Some(ItemKind::Task),
            title: "Fix the welder pump".to_string(),
            status: Some(ItemStatus::Open),
            due: None,
            repeat: None,
            topics: vec![topic("home")],
            project: None,
            person: None,
            provenance: Provenance::Extracted,
            strength: None,
            waiting_on: None,
            update_of: None,
        }],
        answer_note: None,
        sensitivity: Sensitivity::Normal,
        source_run: None,
    }
}

/// A case round-trips through the store with every field, and the list is oldest
/// first — the order and numbering `/tests` shows.
pub async fn add_and_list_round_trip(s: &impl FullStore) {
    let first = s
        .add_golden(case("no, it's a task"), ts("2026-12-08T10:00:00Z"))
        .await
        .unwrap();
    // A richer second case: conversation, item snapshot, answer note, sensitive.
    let second = NewGoldenCase {
        kind: GoldenKind::Answer,
        capture_text: "from the expenses import".to_string(),
        conversation: vec![
            GoldenTurn {
                speaker: Speaker::User,
                text: "what did you import?".to_string(),
            },
            GoldenTurn {
                speaker: Speaker::Bayun,
                text: "Four imports: the shed plans, the book notes.".to_string(),
            },
        ],
        items: vec![GoldenItem {
            kind: ItemKind::Intention,
            title: "Buy a telescope".to_string(),
            body: None,
            status: ItemStatus::Open,
            due: None,
            waiting_on: Some("money".to_string()),
            price: None,
            strength: Some(Strength::Someday),
            url: None,
        }],
        expected: Vec::new(),
        answer_note: Some("asks which part of the expenses import".to_string()),
        sensitivity: Sensitivity::Sensitive,
        source_run: None,
    };
    let added = s
        .add_golden(second, ts("2026-12-08T11:00:00Z"))
        .await
        .unwrap();
    let all = s.golden_cases().await.unwrap();
    assert_eq!(all.len(), 2, "both cases are listed, oldest first");
    assert_eq!(all[0].id, first.id);
    assert_eq!(all[1].id, added.id);
    let second = &all[1];
    assert_eq!(second.kind, GoldenKind::Answer);
    assert_eq!(second.capture_text, "from the expenses import");
    assert_eq!(second.conversation.len(), 2);
    assert_eq!(second.conversation[0].speaker, Speaker::User);
    assert_eq!(second.items.len(), 1);
    assert_eq!(second.items[0].title, "Buy a telescope");
    assert_eq!(
        second.items[0].waiting_on.as_deref(),
        Some("money"),
        "the snapshot carries the key fields"
    );
    assert_eq!(second.expected.len(), 0);
    assert_eq!(
        second.answer_note.as_deref(),
        Some("asks which part of the expenses import")
    );
    assert_eq!(second.sensitivity, Sensitivity::Sensitive);
    assert_eq!(second.created_at, ts("2026-12-08T11:00:00Z"));
    // The first case's expected items survive the JSON round-trip.
    assert_eq!(all[0].expected[0].title, "Fix the welder pump");
    assert_eq!(all[0].expected[0].topics, vec![topic("home")]);
    assert_eq!(all[0].expected[0].provenance, Provenance::Extracted);
}

/// `golden_count` follows add and remove: the count equals the size of the set at
/// every step, and equals the length of `golden_cases` at the end. Only the cases
/// this test saves and removes can change it — nothing else is in the store.
pub async fn golden_count_follows_add_and_remove(s: &impl FullStore) {
    assert_eq!(s.golden_count().await.unwrap(), 0, "an empty set");
    let first = s
        .add_golden(case("first"), ts("2026-12-08T10:00:00Z"))
        .await
        .unwrap();
    let second = s
        .add_golden(case("second"), ts("2026-12-08T11:00:00Z"))
        .await
        .unwrap();
    assert_eq!(s.golden_count().await.unwrap(), 2, "two cases added");
    s.remove_golden(first.id).await.unwrap();
    assert_eq!(
        s.golden_count().await.unwrap(),
        1,
        "removing one takes one out"
    );
    s.remove_golden(second.id).await.unwrap();
    assert_eq!(s.golden_count().await.unwrap(), 0, "the set is empty again");
    assert_eq!(
        s.golden_count().await.unwrap(),
        s.golden_cases().await.unwrap().len() as u32,
        "the count equals the list it replaced"
    );
}

/// `remove` deletes exactly one case; an unknown id is `NotFound`.
pub async fn remove_deletes_one(s: &impl FullStore) {
    let first = s
        .add_golden(case("first"), ts("2026-12-08T10:00:00Z"))
        .await
        .unwrap();
    let second = s
        .add_golden(case("second"), ts("2026-12-08T11:00:00Z"))
        .await
        .unwrap();
    s.remove_golden(first.id).await.unwrap();
    let all = s.golden_cases().await.unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].id, second.id);
    let err = s
        .remove_golden(letopis_core::ids::GoldenCaseId::new())
        .await
        .unwrap_err();
    assert!(
        matches!(err, letopis_core::error::StoreError::NotFound(_)),
        "an unknown id is NotFound: {err:?}"
    );
}

/// The caps the store enforces: a blank or over-long capture text and one turn too
/// many are refused, and nothing is written for them.
pub async fn the_caps_are_enforced(s: &impl FullStore) {
    let mut blank = case("x");
    blank.capture_text = "   ".to_string();
    assert!(
        s.add_golden(blank, ts("2026-12-08T10:00:00Z"))
            .await
            .is_err()
    );
    let mut long = case("x");
    long.capture_text = "x".repeat(MAX_CAPTURE_TEXT + 1);
    assert!(
        s.add_golden(long, ts("2026-12-08T10:00:00Z"))
            .await
            .is_err()
    );
    let mut many = case("x");
    many.conversation = (0..=MAX_CONVERSATION_TURNS)
        .map(|i| GoldenTurn {
            speaker: Speaker::User,
            text: format!("turn {i}"),
        })
        .collect();
    assert!(
        s.add_golden(many, ts("2026-12-08T10:00:00Z"))
            .await
            .is_err()
    );
    assert!(
        s.golden_cases().await.unwrap().is_empty(),
        "a refused case writes nothing"
    );
}

/// `turns_before`: the newest `limit` turns strictly before `before`, oldest first —
/// the window a golden case carries as its recent conversation.
pub async fn turns_before_window(s: &impl FullStore) {
    for (i, at) in [
        "2026-12-08T09:00:00Z",
        "2026-12-08T09:05:00Z",
        "2026-12-08T09:10:00Z",
    ]
    .iter()
    .enumerate()
    {
        s.add_turn(&Turn {
            id: letopis_core::ids::TurnId::new(),
            channel: "dm".to_string(),
            speaker: if i % 2 == 0 {
                Speaker::User
            } else {
                Speaker::Bayun
            },
            text: format!("turn {i}"),
            capture: None,
            sensitivity: Default::default(),
            at: ts(at),
        })
        .await
        .unwrap();
    }
    // A turn in another channel does not mix in.
    s.add_turn(&Turn {
        id: letopis_core::ids::TurnId::new(),
        channel: "other".to_string(),
        speaker: Speaker::User,
        text: "elsewhere".to_string(),
        capture: None,
        sensitivity: Default::default(),
        at: ts("2026-12-08T09:11:00Z"),
    })
    .await
    .unwrap();
    let before = s
        .turns_before("dm", ts("2026-12-08T09:10:00Z"), 10)
        .await
        .unwrap();
    let texts: Vec<&str> = before.iter().map(|t| t.text.as_str()).collect();
    assert_eq!(
        texts,
        vec!["turn 0", "turn 1"],
        "strictly before, oldest first, this channel only"
    );
    let newest = s
        .turns_before("dm", ts("2026-12-08T09:10:00Z"), 1)
        .await
        .unwrap();
    assert_eq!(newest.len(), 1);
    assert_eq!(newest[0].text, "turn 1", "the limit keeps the newest");
}

/// "Already saved" is keyed on the run: the store refuses a second case for a run
/// that already has one (`source_run` is unique), in both stores. Cases without a
/// run — the seed fixtures — never collide.
pub async fn the_same_run_cannot_save_two_cases(s: &impl FullStore) {
    let run = letopis_core::ids::RunId::new();
    let mut first = case("no, it's a task");
    first.source_run = Some(run);
    s.add_golden(first, ts("2026-12-08T10:00:00Z"))
        .await
        .unwrap();
    let mut second = case("a different correction");
    second.source_run = Some(run);
    let err = s
        .add_golden(second, ts("2026-12-08T11:00:00Z"))
        .await
        .unwrap_err();
    assert!(
        matches!(err, letopis_core::error::StoreError::Conflict(_)),
        "the unique key refuses a second case for the run: {err:?}"
    );
    // A case without a run does not collide with the keyed one.
    s.add_golden(case("a seed case"), ts("2026-12-08T12:00:00Z"))
        .await
        .unwrap();
    assert_eq!(s.golden_cases().await.unwrap().len(), 2);
}

/// The proposal rates (`/quality`): decided ones by outcome, the open and
/// deferred ones as undecided; a `Stale` one counts in none.
pub async fn proposal_rates_count_decided_and_undecided(s: &impl FullStore) {
    // Each proposal carries its own evidence item, so the dedupe key (same kind,
    // same sorted evidence set) never collides.
    let proposal = |summary: &str| NewProposal {
        kind: ProposalKind::Link,
        summary: summary.to_string(),
        evidence: vec![letopis_core::ids::ItemId::new()],
        change: letopis_core::change::ChangeSet::new(RunKind::Tidy, None),
        sensitivity: Sensitivity::Normal,
        source_run: None,
    };
    let accepted = s
        .add_proposal(proposal("link the two"), ts("2026-12-08T09:00:00Z"))
        .await
        .unwrap();
    let rejected = s
        .add_proposal(proposal("link the other two"), ts("2026-12-08T09:05:00Z"))
        .await
        .unwrap();
    let open = s
        .add_proposal(proposal("link a third pair"), ts("2026-12-08T09:10:00Z"))
        .await
        .unwrap();
    s.decide_proposal(
        accepted.id,
        ProposalState::Accepted,
        ts("2026-12-08T10:00:00Z"),
    )
    .await
    .unwrap();
    s.decide_proposal(
        rejected.id,
        ProposalState::Rejected,
        ts("2026-12-08T10:05:00Z"),
    )
    .await
    .unwrap();
    let rates = s.proposal_rates().await.unwrap();
    assert_eq!(rates.len(), 1, "only the kinds with proposals");
    assert_eq!(rates[0].kind, ProposalKind::Link);
    assert_eq!(rates[0].accepted, 1);
    assert_eq!(rates[0].rejected, 1);
    assert_eq!(rates[0].undecided, 1, "the open one waits");
    let _ = open;
}
