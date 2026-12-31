//! `letopis preview`: the picking paths run over a memory store and a fake clock with
//! the refusing model port; no database.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

use async_trait::async_trait;
use letopis_core::capture::FileRef;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, RunKind};
use letopis_core::chat::ChannelRef;
use letopis_core::error::{FetchError, FileError, ModelError};
use letopis_core::item::ItemKind;
use letopis_core::model::TranscribeHint;
use letopis_core::ports::{
    ChangeLogRead, FileStore, JobQueue, KnowledgeWrite, KvStore, PageFetcher, ProposalRepo,
    Transcriber,
};
use letopis_core::proposal::{NewProposal, ProposalKind};
use letopis_core::web_page::Page;
use letopis_engine::deps::Deps;
use letopis_engine::dream::{DreamReport, GateCounts, ModuleEntry};
use letopis_hub::NullChat;
use letopis_hub::preview::{NoModels, PreviewWhat, preview};
use letopis_testkit::{FakeClock, MemoryStore, fixtures};
use std::sync::Arc;

/// A file store that is never used.
struct NoFiles;

#[async_trait]
impl FileStore for NoFiles {
    async fn put(&self, _: &[u8], _: &str, _: Option<&str>) -> Result<FileRef, FileError> {
        Err(FileError::Io("preview stores no files".into()))
    }
    async fn get(&self, _: &str) -> Result<Vec<u8>, FileError> {
        Err(FileError::Io("preview reads no files".into()))
    }
}

/// A transcriber that is never used.
struct NoSpeech;

#[async_trait]
impl Transcriber for NoSpeech {
    async fn transcribe(
        &self,
        _: &[u8],
        _: &str,
        _: &TranscribeHint,
    ) -> Result<String, ModelError> {
        Err(ModelError::Call("preview transcribes nothing".into()))
    }
}

/// A fetcher that is never used.
struct NoFetch;

#[async_trait]
impl PageFetcher for NoFetch {
    async fn fetch(&self, url: &str) -> Result<Page, FetchError> {
        Err(FetchError::Network {
            message: format!("preview fetches nothing ({url})"),
        })
    }
}

/// A memory store, a fake clock at `now`, and deps over them with the refusing models.
struct Bed {
    store: Arc<MemoryStore>,
    clock: Arc<FakeClock>,
    models: Arc<NoModels>,
}

impl Bed {
    fn new(now: &str) -> Self {
        Self {
            store: Arc::new(MemoryStore::new()),
            clock: Arc::new(FakeClock::at(fixtures::ts(now))),
            models: Arc::new(NoModels::new()),
        }
    }

    fn deps(&self) -> Deps {
        Deps {
            store: self.store.clone(),
            files: Arc::new(NoFiles),
            models: self.models.clone(),
            transcriber: Arc::new(NoSpeech),
            fetcher: Arc::new(NoFetch),
            clock: self.clock.clone(),
            chat: Arc::new(NullChat),
            embedder: None,
            notifier: None,
            home: vec![ChannelRef("dm".to_string())],
            morning_on_first_message: false,
            morning_at: None,
            quiet_hours: None,
            attention: Default::default(),
        }
    }

    async fn show(&self, what: PreviewWhat) -> String {
        preview(&self.deps(), &self.models, what).await.unwrap()
    }

    /// Applies one create of `kind` titled `title` on `topic` as a `run` at `at`.
    async fn create(&self, run: RunKind, kind: ItemKind, title: &str, topic: &str, at: &str) {
        let mut draft = ItemDraft::new(kind, title);
        draft.topics = vec![fixtures::topic(topic)];
        let set = ChangeSet {
            run,
            capture: None,
            ops: vec![ChangeOp::Create {
                draft,
                reason: "test fixture".to_string(),
            }],
            role: None,
            model: None,
        };
        self.store.apply(set, fixtures::ts(at)).await.unwrap();
    }

    async fn propose(&self, kind: ProposalKind, summary: &str, at: &str) {
        self.store
            .add_proposal(
                NewProposal {
                    kind,
                    summary: summary.to_string(),
                    evidence: Vec::new(),
                    change: ChangeSet::new(RunKind::Tidy, None),
                    sensitivity: letopis_core::item::Sensitivity::Normal,
                    source_run: None,
                },
                fixtures::ts(at),
            )
            .await
            .unwrap();
    }
}

/// Three tasks the user's filing touched three days ago are the cards (follow-ups on
/// the user's own words); each has its reason line, the review would send, and no model was
/// called.
#[tokio::test]
async fn the_review_lists_cards_with_reasons_and_no_model_calls() {
    // Arrange: three tasks filed 3 days ago.
    let bed = Bed::new("2026-12-18T16:00:00Z");
    for title in ["Fix the brake", "Change the oil", "Renew the tyres"] {
        bed.create(
            RunKind::Filing,
            ItemKind::Task,
            title,
            "car",
            "2026-12-15T10:00:00Z",
        )
        .await;
    }
    // Act.
    let text = bed.show(PreviewWhat::Review).await;
    // Assert: every task is a card with its surface and a second (reason) line.
    for title in ["Fix the brake", "Change the oil", "Renew the tyres"] {
        assert!(text.contains(title), "{title} is listed:\n{text}");
    }
    assert!(text.contains("[review]"), "{text}");
    assert!(text.contains("you said this on Tue"), "{text}");
    let card_lines = text.lines().filter(|l| l.starts_with("     ")).count();
    assert!(card_lines >= 6, "a line and a reason per card:\n{text}");
    assert!(text.contains("the review would send 3 of 3"), "{text}");
    assert!(text.trim_end().ends_with("model calls: 0"), "{text}");
    assert_eq!(bed.models.calls(), 0);
}

/// Fewer than the minimum review cards: the review would not send, and it says so. A
/// sibling of the touched task on the same topic is no card.
#[tokio::test]
async fn a_review_under_the_minimum_says_it_would_not_send() {
    let bed = Bed::new("2026-12-18T16:00:00Z");
    bed.create(
        RunKind::Filing,
        ItemKind::Task,
        "Fix the brake",
        "car",
        "2026-12-15T10:00:00Z",
    )
    .await;
    bed.create(
        RunKind::User,
        ItemKind::Task,
        "Change the oil",
        "car",
        "2026-11-20T10:00:00Z",
    )
    .await;
    let text = bed.show(PreviewWhat::Review).await;
    assert!(text.contains("Fix the brake"), "{text}");
    assert!(!text.contains("Change the oil"), "no sibling card:\n{text}");
    assert!(text.contains("the review would not send"), "{text}");
}

/// With no anchors and no night report there is no morning.
#[tokio::test]
async fn a_quiet_morning_prints_no_morning() {
    let bed = Bed::new("2026-12-18T06:05:00Z");
    let text = bed.show(PreviewWhat::Morning).await;
    assert!(text.contains("(no morning)"), "{text}");
    assert!(text.trim_end().ends_with("model calls: 0"), "{text}");
}

/// The cards list is the offer order — newest first — with the offerable total
/// after it.
#[tokio::test]
async fn the_cards_are_listed_newest_first_with_the_total() {
    let bed = Bed::new("2026-12-18T06:05:00Z");
    bed.propose(ProposalKind::Link, "second one", "2026-12-16T10:00:00Z")
        .await;
    bed.propose(ProposalKind::Page, "first one", "2026-12-12T10:00:00Z")
        .await;
    bed.propose(
        ProposalKind::Contradiction,
        "third one",
        "2026-12-17T10:00:00Z",
    )
    .await;
    let text = bed.show(PreviewWhat::Cards).await;
    let first = text.find("first one").unwrap();
    let second = text.find("second one").unwrap();
    let third = text.find("third one").unwrap();
    assert!(third < second && second < first, "newest first:\n{text}");
    assert!(
        text.contains("[page]") && text.contains("2026-12-12"),
        "{text}"
    );
    assert!(text.contains("offerable proposals: 3"), "{text}");
    assert!(text.trim_end().ends_with("model calls: 0"), "{text}");
}

/// Tonight's page candidates are listed with scope key and item count, no phrasing call.
#[tokio::test]
async fn the_pages_list_candidates_without_a_model_call() {
    let bed = Bed::new("2026-12-18T16:00:00Z");
    for n in 1..=4 {
        bed.create(
            RunKind::User,
            ItemKind::Task,
            &format!("Flat job {n}"),
            "flat",
            "2026-12-01T10:00:00Z",
        )
        .await;
    }
    let text = bed.show(PreviewWhat::Pages).await;
    assert!(
        text.contains("flat") && text.contains("(4 items)"),
        "{text}"
    );
    assert!(text.trim_end().ends_with("model calls: 0"), "{text}");
}

/// Everything a preview could write, read back: the kv pairs, the change runs, the queued
/// jobs and the proposals' states.
async fn snapshot(bed: &Bed) -> String {
    let store = &bed.store;
    let mut kv = Vec::new();
    for key in store.kv_keys("").await.unwrap() {
        kv.push((key.clone(), store.kv_get(&key).await.unwrap()));
    }
    let runs: Vec<_> = store
        .recent_runs(None, 1000)
        .await
        .unwrap()
        .into_iter()
        .map(|run| run.run)
        .collect();
    let jobs = store
        .due_counts(fixtures::ts("2030-01-01T00:00:00Z"))
        .await
        .unwrap();
    let mut proposals = Vec::new();
    for kind in [
        ProposalKind::Link,
        ProposalKind::Page,
        ProposalKind::Contradiction,
    ] {
        for p in store.undecided_proposals(kind).await.unwrap() {
            proposals.push((p.id, p.state));
        }
    }
    format!("{kv:?}\n{runs:?}\n{jobs:?}\n{proposals:?}")
}

/// A preview of every section leaves the store as it was: the same kv keys, jobs, change
/// runs and proposal states before and after.
#[tokio::test]
async fn a_preview_run_leaves_the_store_unchanged() {
    // Arrange: a store with tasks, a filing, proposals and a page cluster.
    let bed = Bed::new("2026-12-18T16:00:00Z");
    for title in ["Fix the brake", "Change the oil", "Renew the tyres"] {
        bed.create(
            RunKind::User,
            ItemKind::Task,
            title,
            "car",
            "2026-11-20T10:00:00Z",
        )
        .await;
    }
    bed.create(
        RunKind::Filing,
        ItemKind::Note,
        "Noise",
        "car",
        "2026-12-15T10:00:00Z",
    )
    .await;
    for n in 1..=4 {
        bed.create(
            RunKind::User,
            ItemKind::Task,
            &format!("Flat job {n}"),
            "flat",
            "2026-12-01T10:00:00Z",
        )
        .await;
    }
    bed.propose(ProposalKind::Link, "a link", "2026-12-16T10:00:00Z")
        .await;
    bed.propose(ProposalKind::Page, "a page", "2026-12-12T10:00:00Z")
        .await;
    let before = snapshot(&bed).await;
    // Act: every section, twice.
    for _ in 0..2 {
        for what in PreviewWhat::ALL {
            let text = bed.show(what).await;
            assert!(text.trim_end().ends_with("model calls: 0"), "{text}");
        }
    }
    // Assert.
    assert_eq!(snapshot(&bed).await, before, "the preview wrote something");
}

/// A night of pages and summaries housekeeping alone prints no morning; a tidy note
/// for the day prints "Overnight I tidied: …".
#[tokio::test]
async fn the_morning_preview_follows_the_tidy_note_not_the_housekeeping() {
    let bed = Bed::new("2026-12-18T06:05:00Z");
    bed.store
        .kv_set(
            "dream:report:2026-12-18",
            &serde_json::to_value(DreamReport::woke(
                "2026-12-18".parse().unwrap(),
                fixtures::ts("2026-12-18T01:30:00Z"),
                GateCounts::default(),
                vec![
                    ModuleEntry::ran("pages", Some("proposed 1 page".to_string())),
                    ModuleEntry::ran(
                        "summaries",
                        Some("refreshed 3 project summaries".to_string()),
                    ),
                ],
            ))
            .unwrap(),
        )
        .await
        .unwrap();
    let text = bed.show(PreviewWhat::Morning).await;
    assert!(text.contains("(no morning)"), "{text}");

    let mut draft = ItemDraft::new(ItemKind::Note, "Car noise");
    draft.topics = vec![fixtures::topic("car")];
    let set = ChangeSet {
        run: RunKind::Tidy,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft,
            reason: "tidy".to_string(),
        }],
        role: None,
        model: None,
    };
    let run = bed
        .store
        .apply(set, fixtures::ts("2026-12-18T01:00:00Z"))
        .await
        .unwrap()
        .run;
    bed.store
        .kv_set(
            "tidy:note:2026-12-18",
            &serde_json::json!({ "run": run, "header": "1 refiled", "details": [], "more": 0 }),
        )
        .await
        .unwrap();
    let text = bed.show(PreviewWhat::Morning).await;
    assert!(text.contains("Overnight I tidied: 1 refiled"), "{text}");
    assert!(!text.contains("waiting"), "{text}");
}

impl Bed {
    /// Creates `n` intentions waiting on money with the topic `topic` as a user run;
    /// returns their ids.
    async fn wishes(&self, n: usize, topic: &str) -> Vec<letopis_core::ids::ItemId> {
        let mut ids = Vec::new();
        for i in 0..n {
            let mut draft = ItemDraft::new(ItemKind::Intention, format!("{topic} wish {i}"));
            draft.waiting_on = Some("money".to_string());
            draft.topics = vec![fixtures::topic(topic)];
            let set = ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![ChangeOp::Create {
                    draft,
                    reason: "test fixture".to_string(),
                }],
                role: None,
                model: None,
            };
            let run = self
                .store
                .apply(set, fixtures::ts("2026-12-01T10:00:00Z"))
                .await
                .unwrap();
            ids.push(run.created(0).unwrap());
        }
        ids
    }

    /// A change set creating a page on the topic `topic`.
    fn page_on_topic(topic: &str, question: &str) -> ChangeSet {
        ChangeSet {
            run: RunKind::Page,
            capture: None,
            ops: vec![ChangeOp::CreatePage {
                question: question.to_string(),
                scope: letopis_core::pages::PageScope::Topic {
                    topic: fixtures::topic(topic),
                },
                built_in: None,
                sensitivity: letopis_core::item::Sensitivity::Normal,
                reason: "test fixture".to_string(),
            }],
            role: None,
            model: None,
        }
    }
}

/// A dropped candidate says why: it overlaps a held page, or its page was accepted and
/// then undone.
#[tokio::test]
async fn the_pages_say_why_a_candidate_was_dropped() {
    let bed = Bed::new("2026-12-18T16:00:00Z");
    let now = fixtures::ts("2026-12-18T16:00:00Z");
    // Four items waiting on money, all with the topic `car`; a page already holds the topic.
    bed.wishes(4, "car").await;
    bed.store
        .apply(
            Bed::page_on_topic("car", "What is going on with the car?"),
            now,
        )
        .await
        .unwrap();
    // Four more with the topic `flat`, whose page was accepted and then undone: the
    // proposal stays accepted and no page holds the scope.
    let flat = bed.wishes(4, "flat").await;
    let accepted = bed
        .store
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Page,
                summary: "A page for the flat".to_string(),
                evidence: flat,
                change: Bed::page_on_topic("flat", "What about the flat?"),
                sensitivity: letopis_core::item::Sensitivity::Normal,
                source_run: None,
            },
            now,
        )
        .await
        .unwrap();
    bed.store
        .decide_proposal(
            accepted.id,
            letopis_core::proposal::ProposalState::Accepted,
            now,
        )
        .await
        .unwrap();

    let text = bed.show(PreviewWhat::Pages).await;
    assert!(
        text.contains(
            "dropped: waiting:money (8 items): overlaps the page \"What is going on with the car?\""
        ),
        "{text}"
    );
    assert!(
        text.contains("dropped: topic:flat (4 items): its page was accepted and undone"),
        "{text}"
    );
    assert!(text.contains("(no page candidates)"), "{text}");
    assert!(text.trim_end().ends_with("model calls: 0"), "{text}");
}
