//! Test-only helpers shared by the hub's unit tests: the [`Unused`] ports and
//! the [`deps`] builder the eval, scheduler and serve tests build over. One copy for
//! the three, so a port added to [`Deps`] is filled in one place. Test-only by design:
//! the module compiles under `cfg(test)` only.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use letopis_core::capture::FileRef;
use letopis_core::chat::{InteractionRef, MessageRef, Outbound};
use letopis_core::error::{ChatError, FetchError, FileError, ModelError};
use letopis_core::ids::ItemId;
use letopis_core::item::Item;
use letopis_core::model::{ModelRequest, ModelResponse, ProviderStatus, TranscribeHint};
use letopis_core::pages::KnowledgePage;
use letopis_core::ports::{
    ChatGateway, FileStore, LinkInfo, Models, PageFetcher, Transcriber, VaultWriter,
};
use letopis_core::web_page::Page;
use letopis_engine::deps::{Deps, Store};
use letopis_engine::vault_export::{NoteRenderer, PageNoteRenderer};
use letopis_testkit::FakeClock;

use crate::pricing::PriceListSource;

/// The ports a test never calls: any use is a test bug. The field names the test in
/// the error texts ("the check", "the tick", "the lane test").
pub struct Unused(
    /// The test's name in the ports' error texts.
    pub &'static str,
);

#[async_trait]
impl FileStore for Unused {
    async fn put(&self, _: &[u8], _: &str, _: Option<&str>) -> Result<FileRef, FileError> {
        Err(FileError::Io(format!("{} does not store files", self.0)))
    }
    async fn get(&self, sha: &str) -> Result<Vec<u8>, FileError> {
        Err(FileError::NotFound(sha.to_string()))
    }
}

#[async_trait]
impl Models for Unused {
    async fn complete(&self, _: ModelRequest) -> Result<ModelResponse, ModelError> {
        Err(ModelError::Call(format!("{} does not call models", self.0)))
    }
    async fn status(&self) -> Vec<ProviderStatus> {
        Vec::new()
    }
}

#[async_trait]
impl Transcriber for Unused {
    async fn transcribe(
        &self,
        _: &[u8],
        _: &str,
        _: &TranscribeHint,
    ) -> Result<String, ModelError> {
        Err(ModelError::Call(format!("{} does not transcribe", self.0)))
    }
}

#[async_trait]
impl PageFetcher for Unused {
    async fn fetch(&self, url: &str) -> Result<Page, FetchError> {
        Err(FetchError::Network {
            message: format!("{} does not fetch {url}", self.0),
        })
    }
}

#[async_trait]
impl ChatGateway for Unused {
    async fn send(&self, _: Outbound) -> Result<MessageRef, ChatError> {
        Err(ChatError::Refused(format!("{} does not chat", self.0)))
    }
    async fn edit(&self, _: &MessageRef, _: Outbound) -> Result<(), ChatError> {
        Err(ChatError::Refused(format!("{} does not chat", self.0)))
    }
    async fn react(&self, _: &MessageRef, _: &str) -> Result<(), ChatError> {
        Err(ChatError::Refused(format!("{} does not chat", self.0)))
    }
    async fn unreact(&self, _: &MessageRef, _: &str) -> Result<(), ChatError> {
        Err(ChatError::Refused(format!("{} does not chat", self.0)))
    }
    async fn respond(&self, _: &InteractionRef, _: Outbound) -> Result<(), ChatError> {
        Err(ChatError::Refused(format!("{} does not chat", self.0)))
    }
    async fn acknowledge(&self, _: &InteractionRef) -> Result<(), ChatError> {
        Err(ChatError::Refused(format!("{} does not chat", self.0)))
    }
}

/// The vault export's renderer and writer: the tests never export.
impl NoteRenderer for Unused {
    fn render_all(
        &self,
        _: &[Item],
        _: &[LinkInfo],
        _: jiff::civil::Date,
    ) -> Vec<(String, String)> {
        Vec::new()
    }
}

impl PageNoteRenderer for Unused {
    fn render_pages(
        &self,
        _: &[KnowledgePage],
        _: &BTreeMap<ItemId, String>,
    ) -> Vec<(String, String)> {
        Vec::new()
    }
}

#[async_trait]
impl VaultWriter for Unused {
    async fn write(&self, _: &str, _: &str) -> Result<(), FileError> {
        Err(FileError::Io(format!(
            "{} does not write the vault",
            self.0
        )))
    }
    async fn read(&self, path: &str) -> Result<Option<String>, FileError> {
        Err(FileError::Io(format!("{} does not read {path}", self.0)))
    }
    async fn remove(&self, path: &str) -> Result<(), FileError> {
        Err(FileError::Io(format!("{} does not remove {path}", self.0)))
    }
    async fn list(&self) -> Result<Vec<String>, FileError> {
        Err(FileError::Io(format!("{} does not list", self.0)))
    }
}

/// The price list source: the tests never refresh prices.
#[async_trait]
impl PriceListSource for Unused {
    async fn fetch_price_list(&self, _: &str) -> Result<Vec<u8>, FetchError> {
        Err(FetchError::Network {
            message: format!("{} does not fetch the price list", self.0),
        })
    }
}

/// Deps over the store and a fake clock; `subject` names the test in the
/// [`Unused`] ports' error texts. The tests use only what they name.
pub fn deps(store: Arc<dyn Store>, clock: Arc<FakeClock>, subject: &'static str) -> Deps {
    Deps {
        store,
        files: Arc::new(Unused(subject)),
        models: Arc::new(Unused(subject)),
        transcriber: Arc::new(Unused(subject)),
        fetcher: Arc::new(Unused(subject)),
        clock,
        chat: Arc::new(Unused(subject)),
        embedder: None,
        notifier: None,
        home: Vec::new(),
        morning_on_first_message: false,
        morning_at: None,
        quiet_hours: None,
        attention: Default::default(),
    }
}
