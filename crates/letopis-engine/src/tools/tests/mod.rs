//! Unit tests for the tool registry and its tools against the in-memory store:
//! the harness (the fakes and the contexts) lives here, the `look_up` tests in
//! [`look_up`] and the page, image and registry tests in [`pages`].

use super::*;
use crate::deps::{Deps, Store};
use async_trait::async_trait;
use letopis_core::capture::FileRef;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind};
use letopis_core::chat::{InteractionRef, MessageRef, Outbound};
use letopis_core::error::{ChatError, FetchError, FileError, ModelError};
use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, ItemStatus, Sensitivity};
use letopis_core::model::TranscribeHint;
use letopis_core::ports::{ChatGateway, Clock, FileStore, PageFetcher, Transcriber};
use letopis_core::web_page::Page;
use letopis_testkit::{FakeClock, MemoryStore, ScriptedModels};

mod calculate;
mod fetch_links;
mod history;
mod look_up;
mod pages;

/// A page fetcher that always answers with the same result.
struct StubFetcher(Result<Page, FetchError>);

#[async_trait]
impl PageFetcher for StubFetcher {
    async fn fetch(&self, _url: &str) -> Result<Page, FetchError> {
        match &self.0 {
            Ok(page) => Ok(page.clone()),
            Err(e) => Err(e.clone()),
        }
    }
}

/// A file store the tools never touch; any use is a test bug.
#[derive(Debug, Default)]
struct UnusedFiles;

#[async_trait]
impl FileStore for UnusedFiles {
    async fn put(
        &self,
        _bytes: &[u8],
        _mime: &str,
        _name: Option<&str>,
    ) -> Result<FileRef, FileError> {
        Err(FileError::Io("the tools do not store files".into()))
    }

    async fn get(&self, _sha256: &str) -> Result<Vec<u8>, FileError> {
        Err(FileError::Io("the tools do not read files".into()))
    }
}

/// A transcriber the tools never touch.
#[derive(Debug, Default)]
struct UnusedTranscriber;

#[async_trait]
impl Transcriber for UnusedTranscriber {
    async fn transcribe(
        &self,
        _audio: &[u8],
        _mime: &str,
        _hint: &TranscribeHint,
    ) -> Result<String, ModelError> {
        Err(ModelError::Call("the tools do not transcribe".into()))
    }
}

/// A chat gateway the tools never touch; sends succeed and go nowhere.
#[derive(Debug, Default)]
struct UnusedChat;

#[async_trait]
impl ChatGateway for UnusedChat {
    async fn send(&self, message: Outbound) -> Result<MessageRef, ChatError> {
        Ok(MessageRef {
            channel: message.channel,
            id: "msg".into(),
        })
    }

    async fn edit(&self, _target: &MessageRef, _message: Outbound) -> Result<(), ChatError> {
        Ok(())
    }

    async fn react(&self, _target: &MessageRef, _emoji: &str) -> Result<(), ChatError> {
        Ok(())
    }

    async fn unreact(&self, _target: &MessageRef, _emoji: &str) -> Result<(), ChatError> {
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

/// A `ToolCtx` over a fresh in-memory store, with no images and no allowed URLs unless
/// the test sets them.
pub(super) fn ctx(fetcher: Result<Page, FetchError>) -> ToolCtx {
    ctx_with(fetcher, vec![], vec![])
}

/// A `ToolCtx` with given numbered images ("sha256", sensitivity) and allowed URLs.
pub(super) fn ctx_with(
    fetcher: Result<Page, FetchError>,
    images: Vec<(&str, Sensitivity)>,
    urls: Vec<&str>,
) -> ToolCtx {
    let deps = Deps {
        store: Arc::new(MemoryStore::new()),
        files: Arc::new(UnusedFiles),
        models: Arc::new(ScriptedModels::new()),
        transcriber: Arc::new(UnusedTranscriber),
        fetcher: Arc::new(StubFetcher(fetcher)),
        clock: Arc::new(FakeClock::new()),
        chat: Arc::new(UnusedChat),
        embedder: None,
        notifier: None,
        home: Vec::new(),
        morning_on_first_message: false,
        morning_at: None,
        quiet_hours: None,
        attention: Default::default(),
    };
    ToolCtx {
        deps,
        numbered_images: images
            .into_iter()
            .map(|(sha256, sensitivity)| ToolImage {
                sha256: sha256.to_string(),
                sensitivity,
            })
            .collect(),
        allowed_urls: Mutex::new(urls.into_iter().map(str::to_string).collect()),
        sensitivity: Mutex::new(Sensitivity::Normal),
        shown: Mutex::new(Vec::new()),
        state: AnswerState::new("the user's own words"),
        numbered_items: Mutex::new(Vec::new()),
        numbered_pages: Vec::new(),
        capture: None,
    }
}

/// Seeds one item of `kind` with `title`, `body` and `sensitivity`, and returns its id.
pub(super) async fn seed(
    store: &Arc<dyn Store>,
    kind: ItemKind,
    title: &str,
    body: &str,
    sensitivity: Sensitivity,
) -> ItemId {
    let mut draft = ItemDraft::new(kind, title);
    draft.body = body.to_string();
    draft.sensitivity = sensitivity;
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
    store
        .apply(set, FakeClock::new().now())
        .await
        .unwrap()
        .created(0)
        .expect("a create makes an item")
}

/// Seeds one item of `kind` titled `title`, then closes it with `status` (a user
/// run), and returns its id.
pub(super) async fn seed_closed(
    store: &Arc<dyn Store>,
    kind: ItemKind,
    title: &str,
    status: ItemStatus,
) -> ItemId {
    let id = seed(store, kind, title, "", Sensitivity::Normal).await;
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
    store.apply(set, FakeClock::new().now()).await.unwrap();
    id
}

#[test]
fn the_registry_lists_and_finds_the_standard_tools() {
    let tools = Tools::standard();
    assert!(tools.get("look_up").is_some());
    assert!(tools.get("look_up_history").is_some());
    assert!(tools.get("fetch_page").is_some());
    assert!(tools.get("show_images").is_some());
    assert!(tools.get("expand").is_some());
    assert!(tools.get("read_page").is_some());
    assert!(tools.get("fetch_links").is_some());
    assert!(tools.get("calculate").is_some());
    assert!(tools.get("nope").is_none());
    let described = tools.describe_all();
    assert!(described.contains("look_up"));
    assert!(described.contains("look_up_history"));
    assert!(described.contains("fetch_page"));
    assert!(described.contains("show_images"));
    assert!(described.contains("expand"));
    assert!(described.contains("read_page"));
    assert!(described.contains("fetch_links"));
    assert!(described.contains("calculate"));
    assert_eq!(described.lines().count(), 8);
}
