//! The shared harness for the engine's integration tests: an in-memory store, a fake
//! clock, scripted models, and the `Deps` built from them.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// The harness is compiled into every integration test binary; a given binary may use only
// part of it, and that is not a bug worth a warning per binary.
#![allow(dead_code)]

pub mod dream;
pub mod fakes;

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::capture::{
    Capture, CaptureKind, CaptureSource, CaptureStatus, FileRef, NewCapture,
};
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind};
use letopis_core::chat::{ChannelRef, InteractionRef, MessageRef, Outbound};
use letopis_core::error::{ChatError, FetchError, FileError, ModelError};
use letopis_core::ids::{CaptureId, ItemId, JobId, RunId};
use letopis_core::item::{Item, ItemKind, ItemStatus, Sensitivity};
use letopis_core::job::{Job, JobKind};
use letopis_core::model::TranscribeHint;
use letopis_core::ports::{
    CaptureRepo, ChatGateway, Clock, FileStore, ItemQuery, ItemRead, KnowledgeWrite, PageFetcher,
    ProposalRepo, Transcriber,
};
use letopis_core::proposal::Proposal;
use letopis_core::web_page::Page;
use letopis_engine::deps::Deps;
use letopis_engine::quick_pass::QuickPass;
use letopis_testkit::{FakeClock, Hook, HookedStore, MemoryStore, ScriptedModels};
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// A store over `inner` that closes `id` to `status` on its first `items_by_id`
/// call: the item is closed after the search and before the items read, so the
/// prompt carries it closed and the apply-time guards meet it closed — the window
/// the live system gives them.
pub fn close_between_search_and_items(
    inner: Arc<MemoryStore>,
    id: ItemId,
    status: ItemStatus,
    at: Timestamp,
) -> Arc<HookedStore> {
    let fired = Arc::new(AtomicBool::new(false));
    let closer = inner.clone();
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id,
            patch: ItemPatch {
                status: Some(status),
                ..ItemPatch::default()
            },
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    Arc::new(HookedStore::new(inner, move |name| match name {
        "items_by_id" if !fired.swap(true, Ordering::SeqCst) => {
            let closer = closer.clone();
            let set = set.clone();
            Hook::Run(Box::pin(async move {
                closer.apply(set, at).await.unwrap();
            }))
        }
        _ => Hook::Pass,
    }))
}

/// A claimed-style `process_capture` job for `capture`, attempt `attempt` of
/// `max_attempts`.
pub fn process_job(capture: CaptureId, attempt: u32, max_attempts: u32) -> Job {
    Job {
        id: JobId::new(),
        kind: JobKind::process_capture(),
        payload: json!({ "capture": capture }),
        attempt,
        max_attempts,
        unique_key: None,
    }
}

/// A claimed-style `process_capture` job for `capture` that carries the user's
/// source message, as the Discord intake queues it.
pub fn process_job_from(
    capture: CaptureId,
    attempt: u32,
    max_attempts: u32,
    source: MessageRef,
) -> Job {
    Job {
        id: JobId::new(),
        kind: JobKind::process_capture(),
        payload: json!({ "capture": capture, "source": source }),
        attempt,
        max_attempts,
        unique_key: None,
    }
}

/// An empty file store: this harness never touches files; any use is a test bug.
#[derive(Debug, Default)]
pub struct EmptyFileStore;

#[async_trait]
impl FileStore for EmptyFileStore {
    async fn put(
        &self,
        _bytes: &[u8],
        _mime: &str,
        _name: Option<&str>,
    ) -> Result<FileRef, FileError> {
        Err(FileError::Io("this harness never stores files".into()))
    }

    async fn get(&self, _sha256: &str) -> Result<Vec<u8>, FileError> {
        Err(FileError::Io("this harness never reads files".into()))
    }
}

/// An empty transcriber: any use is a test bug.
#[derive(Debug, Default)]
pub struct EmptyTranscriber;

#[async_trait]
impl Transcriber for EmptyTranscriber {
    async fn transcribe(
        &self,
        _audio: &[u8],
        _mime: &str,
        _hint: &TranscribeHint,
    ) -> Result<String, ModelError> {
        Err(ModelError::Call("this harness never transcribes".into()))
    }
}

/// An empty page fetcher: any use is a test bug.
#[derive(Debug, Default)]
pub struct EmptyPageFetcher;

#[async_trait]
impl PageFetcher for EmptyPageFetcher {
    async fn fetch(&self, url: &str) -> Result<Page, FetchError> {
        Err(FetchError::Network {
            message: format!("this harness never fetches {url}"),
        })
    }
}

/// A recording [`ChatGateway`]: every sent message and every edit is kept, in order,
/// and every reaction and reaction removal is kept too. The other methods succeed
/// without doing anything. With [`fail_edits`](Self::fail_edits) set, every `edit` is
/// refused, as a deleted or over-long message would be. With [`fail_send_at`](Self::fail_send_at)
/// set, the send at that recorded position fails once, as a transient Discord error would.
#[derive(Debug, Default)]
pub struct RecordingChat {
    sent: Mutex<Vec<Outbound>>,
    edits: Mutex<Vec<(MessageRef, Outbound)>>,
    reacts: Mutex<Vec<(String, String)>>,
    unreacts: Mutex<Vec<(String, String)>>,
    fail_edit: AtomicBool,
    fail_send: Mutex<Option<usize>>,
    down: Mutex<Vec<String>>,
}

#[async_trait]
impl ChatGateway for RecordingChat {
    async fn send(&self, message: Outbound) -> Result<MessageRef, ChatError> {
        if self.down.lock().unwrap().contains(&message.channel.0) {
            return Err(ChatError::Temporary(format!(
                "the test channel {} is down",
                message.channel.0
            )));
        }
        let position = self.sent.lock().unwrap().len() + 1;
        if *self.fail_send.lock().unwrap() == Some(position) {
            // The one failure; every later send goes through.
            *self.fail_send.lock().unwrap() = None;
            return Err(ChatError::Temporary("the test chat is down".to_string()));
        }
        let target = MessageRef {
            channel: message.channel.clone(),
            id: format!("msg-{position}"),
        };
        self.sent.lock().unwrap().push(message);
        Ok(target)
    }

    async fn edit(&self, target: &MessageRef, message: Outbound) -> Result<(), ChatError> {
        if self.fail_edit.load(Ordering::SeqCst) {
            return Err(ChatError::Refused("the message was deleted".to_string()));
        }
        self.edits.lock().unwrap().push((target.clone(), message));
        Ok(())
    }

    async fn react(&self, target: &MessageRef, emoji: &str) -> Result<(), ChatError> {
        self.reacts
            .lock()
            .unwrap()
            .push((target.id.clone(), emoji.to_string()));
        Ok(())
    }

    async fn unreact(&self, target: &MessageRef, emoji: &str) -> Result<(), ChatError> {
        self.unreacts
            .lock()
            .unwrap()
            .push((target.id.clone(), emoji.to_string()));
        Ok(())
    }

    async fn respond(
        &self,
        _interaction: &InteractionRef,
        _message: Outbound,
    ) -> Result<(), ChatError> {
        Ok(())
    }

    async fn acknowledge(&self, _interaction: &InteractionRef) -> Result<(), ChatError> {
        Ok(())
    }
}

impl RecordingChat {
    /// Everything sent so far, in order.
    pub fn sent(&self) -> Vec<Outbound> {
        self.sent.lock().unwrap().clone()
    }

    /// The texts of everything sent so far, in order.
    pub fn sent_texts(&self) -> Vec<String> {
        self.sent().into_iter().map(|m| m.text).collect()
    }

    /// Every edit so far, in order: the message's target and its new content.
    pub fn edits(&self) -> Vec<(MessageRef, Outbound)> {
        self.edits.lock().unwrap().clone()
    }

    /// Every reaction so far: the message id and the emoji.
    pub fn reacts(&self) -> Vec<(String, String)> {
        self.reacts.lock().unwrap().clone()
    }

    /// Every reaction removal so far: the message id and the emoji.
    pub fn unreacts(&self) -> Vec<(String, String)> {
        self.unreacts.lock().unwrap().clone()
    }

    /// Makes every later `edit` fail, as a deleted or over-long message would.
    pub fn fail_edits(&self) {
        self.fail_edit.store(true, Ordering::SeqCst);
    }

    /// Makes every send to `channel` fail, as a platform that is down would; sends to other
    /// channels are recorded.
    pub fn fail_channel(&self, channel: &str) {
        self.down.lock().unwrap().push(channel.to_string());
    }

    /// Makes the send at recorded-send count `n` (1-based) fail once, as a transient
    /// Discord error would; every other send is recorded.
    pub fn fail_send_at(&self, n: usize) {
        *self.fail_send.lock().unwrap() = Some(n);
    }
}

/// The harness: an in-memory store, a fake clock starting 2026-12-08 10:00 UTC (12:00
/// in Sofia), scripted models and a recording chat.
#[derive(Debug, Default)]
pub struct Testbed {
    /// The in-memory store.
    pub store: Arc<MemoryStore>,
    /// The fake clock.
    pub clock: Arc<FakeClock>,
    /// The scripted models.
    pub models: Arc<ScriptedModels>,
    /// The recording chat gateway.
    pub chat: Arc<RecordingChat>,
}

impl Testbed {
    /// An empty testbed.
    pub fn new() -> Self {
        Self::default()
    }

    /// The deps for the service under test. The home channel is the testbed's `"dm"`;
    /// no notifier and no first-message morning unless the test sets them.
    pub fn deps(&self) -> Deps {
        Deps {
            store: self.store.clone(),
            files: Arc::new(EmptyFileStore),
            models: self.models.clone(),
            transcriber: Arc::new(EmptyTranscriber),
            fetcher: Arc::new(EmptyPageFetcher),
            clock: self.clock.clone(),
            chat: self.chat.clone(),
            embedder: None,
            notifier: None,
            home: vec![ChannelRef("dm".to_string())],
            morning_on_first_message: false,
            morning_at: None,
            quiet_hours: None,
            attention: Default::default(),
        }
    }

    /// Saves a text capture at `sensitivity` on the Discord channel "dm", enriches it (so
    /// its status is `Enriched`) and returns its id.
    pub async fn save_capture_with(&self, text: &str, sensitivity: Sensitivity) -> CaptureId {
        self.save_capture_at(text, sensitivity, self.clock.now())
            .await
    }

    /// Saves a text capture **said at** `said_at` (the clock is wherever it is) at
    /// `sensitivity` on the Discord channel "dm", enriches it and returns its id.
    pub async fn save_capture_at(
        &self,
        text: &str,
        sensitivity: Sensitivity,
        said_at: Timestamp,
    ) -> CaptureId {
        let saved = self
            .store
            .save_capture(
                NewCapture {
                    source: CaptureSource::Discord,
                    kind: CaptureKind::Text,
                    raw_text: text.to_string(),
                    files: Vec::new(),
                    said_at,
                    channel: Some("dm".to_string()),
                    imported_from: None,
                    sensitivity,
                },
                self.clock.now(),
            )
            .await
            .unwrap();
        self.store
            .set_enrichment(saved.id, &Default::default())
            .await
            .unwrap();
        // `set_enrichment` is status-neutral: the fixture marks the capture
        // `Enriched` itself, as the enrichment step does.
        self.store
            .set_capture_status(saved.id, CaptureStatus::Enriched, None, self.clock.now())
            .await
            .unwrap();
        saved.id
    }

    /// Saves a `Normal` enriched text capture and returns its id.
    pub async fn save_enriched_capture(&self, text: &str) -> CaptureId {
        self.save_capture_with(text, Sensitivity::Normal).await
    }

    /// Gives a saved capture a transcript (as enrichment stored it); the raw text stays.
    pub async fn add_transcript(&self, id: CaptureId, transcript: &str) {
        let mut enrichment = self.load(id).await.enrichment;
        enrichment.transcript = Some(transcript.to_string());
        self.store.set_enrichment(id, &enrichment).await.unwrap();
    }

    /// Files a text capture with the scripted `QuickPass` answers (queue them first) and
    /// returns the capture id and the applied run's id, `None` when the filing changed
    /// nothing.
    pub async fn file(&self, text: &str) -> (CaptureId, Option<RunId>) {
        let id = self.save_enriched_capture(text).await;
        let outcome = QuickPass::new(self.deps()).file(id).await.unwrap();
        (id, outcome.run.map(|run| run.run))
    }

    /// The capture as the store holds it.
    pub async fn load(&self, id: CaptureId) -> Capture {
        self.store
            .capture(id)
            .await
            .unwrap()
            .expect("the capture is saved")
    }

    /// Seeds one item of `kind` titled `title` (a create applied as a user run) and
    /// returns its id.
    pub async fn seed(&self, kind: ItemKind, title: &str) -> ItemId {
        self.seed_item(kind, title, Sensitivity::Normal).await
    }

    /// Seeds one item of `kind` with a title and a body (as a user run) and returns its id.
    pub async fn seed_with_body(&self, kind: ItemKind, title: &str, body: &str) -> ItemId {
        let mut draft = ItemDraft::new(kind, title);
        draft.body = body.to_string();
        self.seed_draft_in(draft, None, self.clock.now()).await
    }

    /// Seeds one item from a full draft (a create applied as a user run at the clock's time)
    /// and returns its id.
    pub async fn seed_draft(&self, draft: ItemDraft) -> ItemId {
        self.seed_draft_in(draft, None, self.clock.now()).await
    }

    /// Seeds one item from a full draft, applied as a user run at `at` and linked to
    /// `capture` when given; returns the created item's id.
    pub async fn seed_draft_in(
        &self,
        draft: ItemDraft,
        capture: Option<CaptureId>,
        at: Timestamp,
    ) -> ItemId {
        let mut set = ChangeSet::new(RunKind::User, capture);
        set.ops.push(ChangeOp::Create {
            draft,
            reason: "test fixture".to_string(),
        });
        self.store
            .apply(set, at)
            .await
            .unwrap()
            .created(0)
            .expect("a create makes an item")
    }

    /// Seeds one item from a full draft as a filing run (the kind that carries the user's
    /// own words) at the clock's time, so it counts as focus; returns its id.
    pub async fn seed_filed(&self, draft: ItemDraft) -> ItemId {
        let mut set = ChangeSet::new(RunKind::Filing, None);
        set.ops.push(ChangeOp::Create {
            draft,
            reason: "the user mentioned it".to_string(),
        });
        self.store
            .apply(set, self.clock.now())
            .await
            .unwrap()
            .created(0)
            .expect("a create makes an item")
    }

    /// Seeds one item of `kind` titled `title` at `sensitivity` and returns its id.
    pub async fn seed_item(&self, kind: ItemKind, title: &str, sensitivity: Sensitivity) -> ItemId {
        let mut draft = ItemDraft::new(kind, title);
        draft.sensitivity = sensitivity;
        self.seed_draft_in(draft, None, self.clock.now()).await
    }

    /// Sets an item's status (as a user run), for tests that need a closed item.
    pub async fn set_status(&self, id: ItemId, status: ItemStatus) {
        let set = ChangeSet {
            run: RunKind::User,
            capture: None,
            ops: vec![ChangeOp::Update {
                id,
                patch: ItemPatch {
                    status: Some(status),
                    ..ItemPatch::default()
                },
                reason: "test fixture".to_string(),
            }],
            role: None,
            model: None,
        };
        self.store.apply(set, self.clock.now()).await.unwrap();
    }

    /// The item titled `title`, including removed ones.
    pub async fn item_titled(&self, title: &str) -> Item {
        self.store
            .list_items(&ItemQuery {
                include_closed: true,
                ..ItemQuery::default()
            })
            .await
            .unwrap()
            .into_iter()
            .find(|item| item.title == title)
            .unwrap_or_else(|| panic!("no item titled {title:?}"))
    }

    /// Seeds `n` open link proposals, each over its own live note (so none dedupes with
    /// another), and returns their ids in the order made.
    pub async fn seed_open_links(&self, n: usize) -> Vec<letopis_core::ids::ProposalId> {
        let mut ids = Vec::new();
        for i in 0..n {
            let note = self
                .seed(ItemKind::Note, &format!("Backlog note {i}"))
                .await;
            let proposal = self
                .store
                .add_proposal(
                    letopis_core::proposal::NewProposal {
                        kind: letopis_core::proposal::ProposalKind::Link,
                        summary: format!("Backlog link {i}"),
                        evidence: vec![note],
                        change: ChangeSet::new(RunKind::Tidy, None),
                        sensitivity: Sensitivity::Normal,
                        source_run: None,
                    },
                    self.clock.now(),
                )
                .await
                .unwrap();
            ids.push(proposal.id);
        }
        ids
    }

    /// The open proposals, oldest first.
    pub async fn open_proposals(&self) -> Vec<Proposal> {
        self.store
            .open_proposals(10, self.clock.now())
            .await
            .unwrap()
    }
}
