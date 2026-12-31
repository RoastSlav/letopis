//! Shared harness fakes: a chat that refuses everything, an in-memory file store, a
//! recording notifier, a recording page fetcher, a recording embedder and a fixed answer.

use async_trait::async_trait;
use letopis_core::capture::{Capture, FileRef};
use letopis_core::chat::{InteractionRef, MessageRef, Outbound, Push};
use letopis_core::error::{ChatError, FetchError, FileError, ModelError};
use letopis_core::ports::{Embedder, Notifier, PageFetcher};
use letopis_core::web_page::Page;
use letopis_engine::answer_port::{Answer, Answering};
use letopis_engine::error::EngineError;
use std::sync::Mutex;

/// Locks, recovering from a poisoned lock (a failing assert must not wedge the rest).
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A deterministic fake hash: FNV-1a, enough for a test double.
fn fake_sha(bytes: &[u8]) -> String {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// A [`letopis_core::ports::ChatGateway`] that refuses every call: for tests whose
/// service never sends, so a send would be a test bug.
#[derive(Debug, Default)]
pub struct RefusingChat;

#[async_trait]
impl letopis_core::ports::ChatGateway for RefusingChat {
    async fn send(&self, _: Outbound) -> Result<MessageRef, ChatError> {
        Err(ChatError::Refused("the test chat refuses".to_string()))
    }

    async fn edit(&self, _: &MessageRef, _: Outbound) -> Result<(), ChatError> {
        Err(ChatError::Refused("the test chat refuses".to_string()))
    }

    async fn react(&self, _: &MessageRef, _: &str) -> Result<(), ChatError> {
        Err(ChatError::Refused("the test chat refuses".to_string()))
    }

    async fn unreact(&self, _: &MessageRef, _: &str) -> Result<(), ChatError> {
        Err(ChatError::Refused("the test chat refuses".to_string()))
    }

    async fn respond(&self, _: &InteractionRef, _: Outbound) -> Result<(), ChatError> {
        Err(ChatError::Refused("the test chat refuses".to_string()))
    }

    async fn acknowledge(&self, _: &InteractionRef) -> Result<(), ChatError> {
        Err(ChatError::Refused("the test chat refuses".to_string()))
    }
}

/// An in-memory [`letopis_core::ports::FileStore`]: bytes keyed by a fake sha, so the
/// tests need no hashing crate.
#[derive(Default)]
pub struct MemoryFileStore {
    files: Mutex<Vec<(String, FileRef, Vec<u8>)>>,
    fail: Mutex<bool>,
}

impl MemoryFileStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Every later `put` fails, like a full disk.
    pub fn fail(&self) {
        *lock(&self.fail) = true;
    }

    /// The bytes stored under a sha, when they are there.
    pub fn bytes(&self, sha: &str) -> Option<Vec<u8>> {
        lock(&self.files)
            .iter()
            .find(|(s, ..)| s == sha)
            .map(|(.., bytes)| bytes.clone())
    }

    /// How many files are stored.
    pub fn len(&self) -> usize {
        lock(&self.files).len()
    }
}

#[async_trait]
impl letopis_core::ports::FileStore for MemoryFileStore {
    async fn put(
        &self,
        bytes: &[u8],
        mime: &str,
        name: Option<&str>,
    ) -> Result<FileRef, FileError> {
        if *lock(&self.fail) {
            return Err(FileError::Io("injected failure".to_string()));
        }
        let sha = fake_sha(bytes);
        let r = FileRef {
            sha256: sha.clone(),
            mime: mime.to_string(),
            name: name.map(str::to_string),
            bytes: bytes.len() as u64,
            duration_secs: None,
        };
        let mut files = lock(&self.files);
        if !files.iter().any(|(s, ..)| s == &sha) {
            files.push((sha, r.clone(), bytes.to_vec()));
        }
        Ok(r)
    }

    async fn get(&self, sha256: &str) -> Result<Vec<u8>, FileError> {
        self.bytes(sha256)
            .ok_or_else(|| FileError::NotFound(sha256.to_string()))
    }
}

/// A recording [`Notifier`]; [`failing`](Self::failing) makes every push fail, as a test
/// of "a push failure is logged, not fatal" needs.
#[derive(Debug, Default)]
pub struct RecordingNotifier {
    pushes: Mutex<Vec<Push>>,
    fail: bool,
}

impl RecordingNotifier {
    /// A notifier whose every push fails.
    pub fn failing() -> Self {
        Self {
            pushes: Mutex::new(Vec::new()),
            fail: true,
        }
    }

    /// Every push so far, in order.
    pub fn pushes(&self) -> Vec<Push> {
        self.pushes.lock().unwrap().clone()
    }
}

#[async_trait]
impl Notifier for RecordingNotifier {
    async fn push(&self, push: &Push) -> Result<(), ChatError> {
        if self.fail {
            return Err(ChatError::Refused("the test notifier is down".to_string()));
        }
        self.pushes.lock().unwrap().push(push.clone());
        Ok(())
    }
}

/// A page fetcher that records every URL it is asked for and answers with a copy of
/// `template`, at the requested URL.
pub struct RecordingFetcher {
    template: Page,
    urls: Mutex<Vec<String>>,
}

impl RecordingFetcher {
    /// A fetcher answering with a copy of `template`.
    pub fn new(template: Page) -> Self {
        Self {
            template,
            urls: Mutex::new(Vec::new()),
        }
    }

    /// The URLs fetched so far, in order.
    pub fn urls(&self) -> Vec<String> {
        self.urls.lock().unwrap().clone()
    }
}

#[async_trait]
impl PageFetcher for RecordingFetcher {
    async fn fetch(&self, url: &str) -> Result<Page, FetchError> {
        self.urls.lock().unwrap().push(url.to_string());
        Ok(Page {
            url: url.to_string(),
            final_url: url.to_string(),
            ..self.template.clone()
        })
    }
}

/// A recording [`Embedder`]: every `embed` call's texts are kept,
/// and every text gets the same fixed vector — "the query vector was made" is observable.
pub struct RecordingEmbedder {
    model: &'static str,
    vector: Vec<f32>,
    calls: Mutex<Vec<Vec<String>>>,
}

impl RecordingEmbedder {
    /// An embedder answering with `vector`, attributed to `model`.
    pub fn new(model: &'static str, vector: Vec<f32>) -> Self {
        Self {
            model,
            vector,
            calls: Mutex::new(Vec::new()),
        }
    }

    /// Every `embed` call so far, in order.
    pub fn calls(&self) -> Vec<Vec<String>> {
        self.calls.lock().unwrap().clone()
    }

    /// Every text so far, in order.
    pub fn texts(&self) -> Vec<String> {
        self.calls.lock().unwrap().concat()
    }
}

#[async_trait]
impl Embedder for RecordingEmbedder {
    fn model(&self) -> &str {
        self.model
    }

    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, ModelError> {
        self.calls.lock().unwrap().push(texts.to_vec());
        Ok(texts.iter().map(|_| self.vector.clone()).collect())
    }
}

/// An answering fake: every question gets the same fixed answer and the same images.
pub struct FixedAnswer(pub &'static str, pub &'static [&'static str]);

#[async_trait]
impl Answering for FixedAnswer {
    async fn answer(&self, _capture: &Capture, _question: &str) -> Result<Answer, EngineError> {
        Ok(Answer {
            text: self.0.to_string(),
            images: self.1.iter().map(|sha| (*sha).to_string()).collect(),
            lines: Vec::new(),
            trace: Vec::new(),
        })
    }
}
