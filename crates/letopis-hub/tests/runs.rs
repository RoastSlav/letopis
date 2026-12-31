//! `letopis undo` over the memory store: the listing, the undo by full id and by suffix,
//! and the refusals. No database.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

use async_trait::async_trait;
use letopis_core::capture::FileRef;
use letopis_core::change::{
    ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind, RunSummary, UndoTarget,
};
use letopis_core::chat::ChannelRef;
use letopis_core::error::{FetchError, FileError, ModelError};
use letopis_core::ids::{CaptureId, ItemId, RunId};
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::model::TranscribeHint;
use letopis_core::ports::{
    CaptureRepo, ChangeLogRead, FileStore, ItemRead, KnowledgeWrite, PageFetcher, Transcriber,
};
use letopis_core::web_page::Page;
use letopis_engine::deps::Deps;
use letopis_hub::NullChat;
use letopis_hub::error::HubError;
use letopis_hub::preview::NoModels;
use letopis_hub::runs::{SuffixMatch, match_suffix};
use letopis_testkit::{FakeClock, MemoryStore, fixtures};
use std::sync::Arc;

/// A file store that is never used.
struct NoFiles;

#[async_trait]
impl FileStore for NoFiles {
    async fn put(&self, _: &[u8], _: &str, _: Option<&str>) -> Result<FileRef, FileError> {
        Err(FileError::Io("runs tests store no files".into()))
    }
    async fn get(&self, _: &str) -> Result<Vec<u8>, FileError> {
        Err(FileError::Io("runs tests read no files".into()))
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
        Err(ModelError::Call("runs tests transcribe nothing".into()))
    }
}

/// A fetcher that is never used.
struct NoFetch;

#[async_trait]
impl PageFetcher for NoFetch {
    async fn fetch(&self, url: &str) -> Result<Page, FetchError> {
        Err(FetchError::Network {
            message: format!("runs tests fetch nothing ({url})"),
        })
    }
}

/// A memory store, a fake clock and deps over them with the refusing models.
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
}

/// A task item, filed as a user run.
async fn seed_item(store: &MemoryStore, at: &str) -> ItemId {
    let applied = store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![ChangeOp::Create {
                    draft: ItemDraft::new(ItemKind::Task, "Call the dentist"),
                    reason: "test".into(),
                }],
                role: None,
                model: None,
            },
            fixtures::ts(at),
        )
        .await
        .unwrap();
    applied.created(0).expect("created")
}

/// One update of `id`'s body as a check run; returns the run.
async fn seed_update(store: &MemoryStore, id: ItemId, at: &str) -> RunId {
    store
        .apply(
            ChangeSet {
                run: RunKind::Check,
                capture: None,
                ops: vec![ChangeOp::Update {
                    id,
                    patch: ItemPatch {
                        body: Some("touched".into()),
                        ..Default::default()
                    },
                    reason: "test".into(),
                }],
                role: None,
                model: None,
            },
            fixtures::ts(at),
        )
        .await
        .unwrap()
        .run
}

/// A one-change summary of `run`, for the pure suffix matching step.
fn summary(run: RunId) -> RunSummary {
    RunSummary {
        run,
        kind: RunKind::User,
        capture: None,
        changes: 1,
        at: fixtures::ts("2026-12-08T10:00:00Z"),
        undone: false,
    }
}

/// The listing carries the short ids, the kinds, the counts and the undone marks, in the
/// config's zone; an empty log says so.
#[tokio::test]
async fn lists_recent_runs_with_short_ids_and_undone_marks() {
    let bed = Bed::new("2026-12-08T10:00:00Z");
    assert_eq!(
        letopis_hub::runs::undo(&bed.deps(), None).await.unwrap(),
        "no runs yet"
    );
    let id = seed_item(&bed.store, "2026-12-08T10:00:00Z").await;
    let run = seed_update(&bed.store, id, "2026-12-08T11:00:00Z").await;
    bed.store
        .undo(UndoTarget::Run(run), fixtures::ts("2026-12-08T12:00:00Z"))
        .await
        .unwrap();
    let text = letopis_hub::runs::undo(&bed.deps(), None).await.unwrap();
    let simple: String = run.to_string().chars().filter(|c| *c != '-').collect();
    let short = &simple[simple.len() - 8..];
    let line = text
        .lines()
        .find(|line| line.contains(short))
        .expect("the run is listed with its short id");
    assert!(line.contains("check"), "the kind is named: {line}");
    assert!(line.contains("1 change(s)"), "the count is named: {line}");
    assert!(
        line.contains("(undone)"),
        "the undone mark is there: {line}"
    );
    // 11:00 UTC is 13:00 in Sofia, the fake clock's zone.
    assert!(line.contains("2026-12-08 13:00"), "the zone's time: {line}");
    let undo_line = text
        .lines()
        .find(|line| line.contains("  undo  "))
        .expect("the undo run is listed");
    assert!(
        !undo_line.contains("(undone)"),
        "the undo run is not undone: {undo_line}"
    );
}

/// A run is undone by its full id and by a suffix of it; the item's body comes back.
#[tokio::test]
async fn undoes_by_suffix_and_by_full_id() {
    let bed = Bed::new("2026-12-08T10:00:00Z");
    let id = seed_item(&bed.store, "2026-12-08T10:00:00Z").await;
    let run = seed_update(&bed.store, id, "2026-12-08T11:00:00Z").await;
    let text = letopis_hub::runs::undo(&bed.deps(), Some(&run.to_string()))
        .await
        .unwrap();
    assert!(text.starts_with("Undone: 1 change(s)"), "{text}");
    assert_eq!(bed.store.item(id).await.unwrap().unwrap().body, "");

    let run2 = seed_update(&bed.store, id, "2026-12-08T12:00:00Z").await;
    let simple: String = run2.to_string().chars().filter(|c| *c != '-').collect();
    let suffix = &simple[simple.len() - 8..];
    let text = letopis_hub::runs::undo(&bed.deps(), Some(suffix))
        .await
        .unwrap();
    assert!(text.starts_with("Undone: 1 change(s)"), "{text}");
    assert_eq!(bed.store.item(id).await.unwrap().unwrap().body, "");
}

/// A suffix too short, one that matches nothing, and two equal suffixes are all refused —
/// the last one through the pure matching step, fed two equal suffixes.
#[tokio::test]
async fn refuses_a_short_unknown_or_ambiguous_suffix() {
    let bed = Bed::new("2026-12-08T10:00:00Z");
    let err = letopis_hub::runs::undo(&bed.deps(), Some("abc"))
        .await
        .unwrap_err();
    assert!(
        matches!(err, HubError::Undo(ref message) if *message == "give at least 6 characters of the run id"),
        "{err:?}"
    );
    let err = letopis_hub::runs::undo(&bed.deps(), Some("zzzzzz"))
        .await
        .unwrap_err();
    assert!(
        matches!(err, HubError::Undo(ref message) if message.starts_with("no run ends in zzzzzz")),
        "{err:?}"
    );
    // Two runs whose no-dash ids end in the same suffix: the matching step says "many".
    let first = RunId(uuid::Uuid::from_u128(
        0x0000_0000_0000_0000_0000_0000_00ab_cd12,
    ));
    let second = RunId(uuid::Uuid::from_u128(
        0x0000_0000_0000_0000_0100_0000_0000_00ab_cd12,
    ));
    assert!(matches!(
        match_suffix("abcd12", &[summary(first), summary(second)]),
        SuffixMatch::Many(2)
    ));
    assert_eq!(
        match_suffix("abcd12", &[summary(first)]),
        SuffixMatch::Found(first)
    );
    assert_eq!(match_suffix("dcba12", &[summary(first)]), SuffixMatch::None);
}

/// A full id the log does not know is refused with its own id named.
#[tokio::test]
async fn an_unknown_full_id_is_refused() {
    let bed = Bed::new("2026-12-08T10:00:00Z");
    let unknown = uuid::Uuid::now_v7();
    let err = letopis_hub::runs::undo(&bed.deps(), Some(&unknown.to_string()))
        .await
        .unwrap_err();
    assert!(
        matches!(err, HubError::Undo(ref message) if *message == format!("no run {unknown}")),
        "{err:?}"
    );
}

/// Undoing the same run twice says it was already undone.
#[tokio::test]
async fn a_second_undo_says_already_undone() {
    let bed = Bed::new("2026-12-08T10:00:00Z");
    let id = seed_item(&bed.store, "2026-12-08T10:00:00Z").await;
    let run = seed_update(&bed.store, id, "2026-12-08T11:00:00Z").await;
    let first = letopis_hub::runs::undo(&bed.deps(), Some(&run.to_string()))
        .await
        .unwrap();
    assert!(first.starts_with("Undone:"), "{first}");
    let second = letopis_hub::runs::undo(&bed.deps(), Some(&run.to_string()))
        .await
        .unwrap();
    assert_eq!(second, "That was already undone.");
}

/// A refused undo comes through as the refusal itself: undo a run, touch
/// the item with a new update, redo the undo run — `HubError::Undo` with the
/// undo's own sentence, which names the run to undo first, so the CLI exits 1 on it.
#[tokio::test]
async fn a_refused_redo_comes_through_as_a_refusal() {
    let bed = Bed::new("2026-12-08T10:00:00Z");
    let id = seed_item(&bed.store, "2026-12-08T10:00:00Z").await;
    let run = seed_update(&bed.store, id, "2026-12-08T11:00:00Z").await;
    bed.store
        .undo(UndoTarget::Run(run), fixtures::ts("2026-12-08T12:00:00Z"))
        .await
        .unwrap();
    let undo_run = bed
        .store
        .recent_runs(Some(RunKind::Undo), 5)
        .await
        .unwrap()
        .remove(0)
        .run;
    // A new update on the item: redoing the undo would overwrite it.
    let touched = seed_update(&bed.store, id, "2026-12-08T12:30:00Z").await;
    let err = letopis_hub::runs::undo(&bed.deps(), Some(&undo_run.to_string()))
        .await
        .unwrap_err();
    let short = touched.to_string().chars().skip(28).collect::<String>();
    assert!(
        matches!(err, HubError::Undo(ref message) if *message == format!(
            "Not undone: it was changed later (check run {short}, 2026-12-08 14:30). Undo that change first."
        )),
        "{err:?}"
    );
}

/// A leftover planted the way an undo before left one: an item
/// updated from a capture said near midnight UTC — so the config zone's date differs
/// from UTC's — the run undone, then the capture planted back with no log row.
async fn seed_leftover(bed: &Bed) -> (ItemId, CaptureId, RunId) {
    let said = fixtures::ts("2026-12-08T23:30:00Z");
    let capture = bed
        .store
        .save_capture(fixtures::text_capture("leftover evidence", said), said)
        .await
        .unwrap()
        .id;
    let item = seed_item(&bed.store, "2026-12-08T10:00:00Z").await;
    let run = bed
        .store
        .apply(
            ChangeSet {
                run: RunKind::Filing,
                capture: Some(capture),
                ops: vec![ChangeOp::Update {
                    id: item,
                    patch: ItemPatch {
                        body: Some("said at the clinic".into()),
                        ..Default::default()
                    },
                    reason: "test".into(),
                }],
                role: None,
                model: None,
            },
            fixtures::ts("2026-12-08T23:31:00Z"),
        )
        .await
        .unwrap()
        .run;
    bed.store
        .undo(UndoTarget::Run(run), fixtures::ts("2026-12-09T00:30:00Z"))
        .await
        .unwrap();
    bed.store.attach_unlogged(item, capture);
    (item, capture, run)
}

/// A leftover on a sensitive item: created sensitive, updated from the near-midnight
/// capture, that run undone, the capture planted back (the leftover case).
async fn seed_sensitive_leftover(bed: &Bed) -> (ItemId, CaptureId) {
    let said = fixtures::ts("2026-12-08T23:30:00Z");
    let capture = bed
        .store
        .save_capture(fixtures::text_capture("sensitive leftover", said), said)
        .await
        .unwrap()
        .id;
    let mut draft = ItemDraft::new(ItemKind::Task, "The confidential note");
    draft.sensitivity = Sensitivity::Sensitive;
    let item = bed
        .store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![ChangeOp::Create {
                    draft,
                    reason: "test".into(),
                }],
                role: None,
                model: None,
            },
            fixtures::ts("2026-12-08T10:00:00Z"),
        )
        .await
        .unwrap()
        .created(0)
        .expect("created");
    let run = bed
        .store
        .apply(
            ChangeSet {
                run: RunKind::Filing,
                capture: Some(capture),
                ops: vec![ChangeOp::Update {
                    id: item,
                    patch: ItemPatch {
                        body: Some("touched".into()),
                        ..Default::default()
                    },
                    reason: "test".into(),
                }],
                role: None,
                model: None,
            },
            fixtures::ts("2026-12-08T23:31:00Z"),
        )
        .await
        .unwrap()
        .run;
    bed.store
        .undo(UndoTarget::Run(run), fixtures::ts("2026-12-09T00:30:00Z"))
        .await
        .unwrap();
    bed.store.attach_unlogged(item, capture);
    (item, capture)
}

/// The last 8 hex of an id — the short form the listing shows.
fn short_id(id: &impl std::fmt::Display) -> String {
    let simple: String = id.to_string().chars().filter(|c| *c != '-').collect();
    simple[simple.len() - 8..].to_string()
}

/// The run id the repair text names after "in run ".
fn repaired_run(text: &str) -> RunId {
    text.split(" in run ")
        .nth(1)
        .and_then(|rest| rest.split(';').next())
        .and_then(|id| id.trim().parse::<RunId>().ok())
        .expect("the repair names its run")
}

/// The dry run lists the leftover — title, capture, said date in the zone, adding run
/// — and writes nothing: the capture stays attached and no run is logged. The capture
/// is said near midnight UTC, so the zone's date (not UTC's) is the one printed.
#[tokio::test]
async fn repair_dry_run_lists_and_writes_nothing() {
    let bed = Bed::new("2026-12-08T10:00:00Z");
    let (item, capture, run) = seed_leftover(&bed).await;
    let before = bed.store.recent_runs(None, 10).await.unwrap().len();
    let text = letopis_hub::runs::repair_evidence(&bed.deps(), false, false)
        .await
        .unwrap();
    assert!(text.contains("Call the dentist"), "{text}");
    assert!(
        text.contains(&short_id(&capture)),
        "the capture's short id: {text}"
    );
    assert!(
        text.contains(&short_id(&run)),
        "the adding run's short id: {text}"
    );
    // 23:30 UTC is 01:30 the next day in Sofia, the fake clock's zone: the zone's
    // date is the one printed, not UTC's.
    assert!(text.contains("2026-12-09"), "the zone's date: {text}");
    assert!(
        !text.contains("2026-12-08"),
        "UTC's date is not printed: {text}"
    );
    assert!(
        text.contains(
            "1 leftover evidence link(s); nothing written. Run again with --yes to remove them."
        ),
        "{text}"
    );
    assert!(
        bed.store
            .item(item)
            .await
            .unwrap()
            .unwrap()
            .captures
            .contains(&capture),
        "the dry run writes nothing"
    );
    assert_eq!(
        bed.store.recent_runs(None, 10).await.unwrap().len(),
        before,
        "no run written"
    );
}

/// A sensitive item's title prints as `(sensitive item <last 8 hex>)` without the
/// flag, and as the title with `--show-sensitive`.
#[tokio::test]
async fn sensitive_titles_need_the_flag() {
    let bed = Bed::new("2026-12-08T10:00:00Z");
    let (item, _) = seed_sensitive_leftover(&bed).await;
    let hidden = letopis_hub::runs::repair_evidence(&bed.deps(), false, false)
        .await
        .unwrap();
    assert!(
        !hidden.contains("The confidential note"),
        "the sensitive title is hidden: {hidden}"
    );
    assert!(
        hidden.contains(&format!("(sensitive item {})", short_id(&item))),
        "the marker with the item's short id: {hidden}"
    );
    let shown = letopis_hub::runs::repair_evidence(&bed.deps(), false, true)
        .await
        .unwrap();
    assert!(
        shown.contains("The confidential note"),
        "the flag prints the title: {shown}"
    );
}

/// The `--yes` summary carries the undo hint only when a link went: a run
/// that removed nothing has nothing to undo.
#[test]
fn the_summary_omits_the_undo_hint_when_nothing_went() {
    let run = RunId::new();
    let none = letopis_hub::runs::removed_summary(0, run);
    assert!(
        !none.contains("undo with"),
        "nothing removed: no undo hint: {none}"
    );
    assert!(
        none.starts_with("removed 0 leftover evidence link(s) in run "),
        "{none}"
    );
    let some = letopis_hub::runs::removed_summary(1, run);
    assert!(
        some.contains(&format!("undo with: letopis undo {run}")),
        "a link went: the undo hint: {some}"
    );
}

/// The repair removes the leftover once — one logged run — and the next listing finds
/// nothing.
#[tokio::test]
async fn repair_removes_once_then_finds_nothing() {
    let bed = Bed::new("2026-12-08T10:00:00Z");
    let (item, capture, _) = seed_leftover(&bed).await;
    let text = letopis_hub::runs::repair_evidence(&bed.deps(), true, false)
        .await
        .unwrap();
    assert!(
        text.starts_with("removed 1 leftover evidence link(s) in run "),
        "{text}"
    );
    let run = repaired_run(&text);
    assert!(
        text.contains(&format!("undo with: letopis undo {run}")),
        "{text}"
    );
    assert!(
        !bed.store
            .item(item)
            .await
            .unwrap()
            .unwrap()
            .captures
            .contains(&capture),
        "the link is gone"
    );
    assert_eq!(
        letopis_hub::runs::repair_evidence(&bed.deps(), false, false)
            .await
            .unwrap(),
        "no leftover evidence"
    );
}

/// Undoing the repair restores the source: the capture is attached again and the next
/// repair lists it again — the state says it is a leftover.
#[tokio::test]
async fn undoing_the_repair_restores_the_source() {
    let bed = Bed::new("2026-12-08T10:00:00Z");
    let (item, capture, _) = seed_leftover(&bed).await;
    let text = letopis_hub::runs::repair_evidence(&bed.deps(), true, false)
        .await
        .unwrap();
    let run = repaired_run(&text);
    bed.store
        .undo(UndoTarget::Run(run), fixtures::ts("2026-12-08T13:00:00Z"))
        .await
        .unwrap();
    assert!(
        bed.store
            .item(item)
            .await
            .unwrap()
            .unwrap()
            .captures
            .contains(&capture),
        "the undo brings the source back"
    );
    let text = letopis_hub::runs::repair_evidence(&bed.deps(), false, false)
        .await
        .unwrap();
    assert!(
        text.contains("1 leftover evidence link(s)"),
        "the repair lists it again: {text}"
    );
}
