//! Enrichment against the in-memory store, a fake clock, scripted models and fake
//! transcriber, page fetcher and file store.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use async_trait::async_trait;
use letopis_core::capture::{
    Capture, CaptureKind, CaptureSource, CaptureStatus, FileRef, ImageNote, NewCapture,
};
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, RunKind};
use letopis_core::error::{FetchError, ModelError};
use letopis_core::ids::{CaptureId, ItemId};
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::model::{Role, TranscribeHint};
use letopis_core::ports::{
    CaptureRepo, Clock, FileStore, KnowledgeWrite, MentionRepo, PageFetcher, Transcriber,
    VocabularyRepo,
};
use letopis_core::prefs::VocabularyEntry;
use letopis_core::web_page::{LinkPage, Page};
use letopis_engine::deps::Deps;
use letopis_engine::enrich::Enricher;
use letopis_engine::error::EngineError;
use letopis_testkit::{FakeClock, MemoryStore, ScriptedModels};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// The vision prompt the enricher sends (same file, included here for comparison).
const DESCRIBE_IMAGE: &str = include_str!("../prompts/describe_image.md");

/// Locks, recovering from a poisoned lock (a failing assert must not wedge the rest).
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A [`Transcriber`] with one scripted answer; every hint and audio is kept.
#[derive(Default)]
struct FakeTranscriber {
    result: Mutex<Option<Result<String, ModelError>>>,
    hints: Mutex<Vec<TranscribeHint>>,
    audio: Mutex<Vec<(Vec<u8>, String)>>,
}

impl FakeTranscriber {
    fn new() -> Self {
        Self::default()
    }

    /// Answers with `text`.
    fn says(&self, text: &str) -> &Self {
        *lock(&self.result) = Some(Ok(text.to_string()));
        self
    }

    /// Fails with `error`.
    fn fails(&self, error: ModelError) -> &Self {
        *lock(&self.result) = Some(Err(error));
        self
    }

    /// Every hint so far, in order.
    fn hints(&self) -> Vec<TranscribeHint> {
        lock(&self.hints).clone()
    }

    /// Every audio so far (bytes, mime), in order.
    fn audio(&self) -> Vec<(Vec<u8>, String)> {
        lock(&self.audio).clone()
    }
}

#[async_trait]
impl Transcriber for FakeTranscriber {
    async fn transcribe(
        &self,
        audio: &[u8],
        mime: &str,
        hint: &TranscribeHint,
    ) -> Result<String, ModelError> {
        lock(&self.hints).push(hint.clone());
        lock(&self.audio).push((audio.to_vec(), mime.to_string()));
        lock(&self.result)
            .clone()
            .unwrap_or_else(|| Err(ModelError::Call("nothing scripted".to_string())))
    }
}

/// A [`PageFetcher`] with per-URL scripted results; every fetch is kept.
#[derive(Default)]
struct FakePageFetcher {
    results: Mutex<HashMap<String, Result<Page, FetchError>>>,
    fetched: Mutex<Vec<String>>,
}

impl FakePageFetcher {
    fn new() -> Self {
        Self::default()
    }

    /// Scripts the result for `url`.
    fn page(&self, url: &str, result: Result<Page, FetchError>) -> &Self {
        lock(&self.results).insert(url.to_string(), result);
        self
    }

    /// Every URL fetched so far, in order.
    fn fetched(&self) -> Vec<String> {
        lock(&self.fetched).clone()
    }
}

#[async_trait]
impl PageFetcher for FakePageFetcher {
    async fn fetch(&self, url: &str) -> Result<Page, FetchError> {
        lock(&self.fetched).push(url.to_string());
        match lock(&self.results).get(url) {
            Some(Ok(page)) => Ok(page.clone()),
            Some(Err(error)) => Err(error.clone()),
            None => Err(FetchError::Network {
                message: format!("no scripted page for {url}"),
            }),
        }
    }
}

/// A readable page for `url`.
fn page(url: &str) -> Page {
    Page {
        url: url.to_string(),
        final_url: url.to_string(),
        title: Some("A page".to_string()),
        description: None,
        site: None,
        price: None,
        brand: None,
        specs: None,
        text: None,
    }
}

/// The whole harness: store, clock, fakes and the enricher under test.
struct Testbed {
    store: Arc<MemoryStore>,
    clock: Arc<FakeClock>,
    files: Arc<common::fakes::MemoryFileStore>,
    models: Arc<ScriptedModels>,
    transcriber: Arc<FakeTranscriber>,
    fetcher: Arc<FakePageFetcher>,
}

impl Testbed {
    fn new() -> Self {
        Self {
            store: Arc::new(MemoryStore::new()),
            clock: Arc::new(FakeClock::new()),
            files: Arc::new(common::fakes::MemoryFileStore::new()),
            models: Arc::new(ScriptedModels::new()),
            transcriber: Arc::new(FakeTranscriber::new()),
            fetcher: Arc::new(FakePageFetcher::new()),
        }
    }

    fn enricher(&self) -> Enricher {
        Enricher::new(Deps {
            store: self.store.clone(),
            files: self.files.clone(),
            models: self.models.clone(),
            transcriber: self.transcriber.clone(),
            fetcher: self.fetcher.clone(),
            clock: self.clock.clone(),
            chat: Arc::new(common::fakes::RefusingChat),
            embedder: None,
            notifier: None,
            home: Vec::new(),
            morning_on_first_message: false,
            morning_at: None,
            quiet_hours: None,
            attention: Default::default(),
        })
    }

    /// Saves a capture: the uploads (bytes, mime) go into the file store first, then the
    /// capture is saved with the kind they imply.
    async fn save(
        &self,
        text: &str,
        sensitivity: Sensitivity,
        uploads: Vec<(&[u8], &str)>,
    ) -> Capture {
        let mut files = Vec::new();
        for (bytes, mime) in uploads {
            files.push(self.files.put(bytes, mime, None).await.unwrap());
        }
        let kind = if files.iter().any(FileRef::is_audio) {
            CaptureKind::Voice
        } else if files.iter().any(FileRef::is_image) {
            CaptureKind::Image
        } else {
            CaptureKind::Text
        };
        self.store
            .save_capture(
                NewCapture {
                    source: CaptureSource::Discord,
                    kind,
                    raw_text: text.to_string(),
                    files,
                    said_at: self.clock.now(),
                    channel: None,
                    imported_from: None,
                    sensitivity,
                },
                self.clock.now(),
            )
            .await
            .unwrap()
    }

    /// Re-reads a capture from the store.
    async fn load(&self, id: CaptureId) -> Capture {
        self.store
            .capture(id)
            .await
            .unwrap()
            .expect("the capture is saved")
    }
}

/// Two links, one fetch failing: the pages are `[Fetched, Failed]` in order, the
/// status is `Enriched`, and there is no error (a failed fetch is data, not a problem).
#[tokio::test]
async fn two_links_one_fetch_fails() {
    let tb = Testbed::new();
    tb.fetcher.page(
        "https://ok.example/page",
        Ok(page("https://ok.example/page")),
    );
    tb.fetcher
        .page("https://bad.example/x", Err(FetchError::NotFound));
    let capture = tb
        .save(
            "look at https://ok.example/page and https://bad.example/x",
            Sensitivity::Normal,
            Vec::new(),
        )
        .await;

    let enrichment = tb.enricher().enrich(capture.id).await.unwrap();

    assert_eq!(
        enrichment.pages,
        vec![
            LinkPage::Fetched(page("https://ok.example/page")),
            LinkPage::Failed {
                url: "https://bad.example/x".to_string(),
                error: FetchError::NotFound,
            },
        ]
    );
    let stored = tb.load(capture.id).await;
    assert_eq!(stored.status, CaptureStatus::Enriched);
    assert_eq!(stored.error, None);
}

/// Voice: the transcript is stored with the vocabulary applied, the hint carried
/// the right form, and a URL spoken in the transcript gets fetched.
#[tokio::test]
async fn voice_transcript_gets_vocabulary_and_links() {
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
    tb.transcriber
        .says("met kubernetis, see https://spoken.example/x");
    tb.fetcher.page(
        "https://spoken.example/x",
        Ok(page("https://spoken.example/x")),
    );
    let capture = tb
        .save(
            "",
            Sensitivity::Normal,
            vec![(b"ogg-bytes".as_slice(), "audio/ogg")],
        )
        .await;

    let enrichment = tb.enricher().enrich(capture.id).await.unwrap();

    assert_eq!(
        enrichment.transcript.as_deref(),
        Some("met Kubernetes, see https://spoken.example/x")
    );
    let hints = tb.transcriber.hints();
    assert_eq!(hints.len(), 1);
    assert_eq!(hints[0].language, None, "language is left to the model");
    assert_eq!(hints[0].vocabulary, vec!["Kubernetes".to_string()]);
    assert_eq!(
        tb.transcriber.audio(),
        vec![(b"ogg-bytes".to_vec(), "audio/ogg".to_string())]
    );
    assert_eq!(
        tb.fetcher.fetched(),
        vec!["https://spoken.example/x".to_string()]
    );
    assert_eq!(
        enrichment.pages,
        vec![LinkPage::Fetched(page("https://spoken.example/x"))]
    );
    let stored = tb.load(capture.id).await;
    assert_eq!(stored.status, CaptureStatus::Enriched);
    assert_eq!(stored.error, None);
}

/// Image: a `Vision` request with one image at the capture's sensitivity, and the
/// description is stored.
#[tokio::test]
async fn image_gets_a_vision_description() {
    let tb = Testbed::new();
    tb.models
        .answer(Role::Vision, "A red box with a price tag: 25.99.");
    let capture = tb
        .save(
            "what is this?",
            Sensitivity::Sensitive,
            vec![(b"png-bytes".as_slice(), "image/png")],
        )
        .await;

    let enrichment = tb.enricher().enrich(capture.id).await.unwrap();

    let requests = tb.models.requests_for(Role::Vision);
    assert_eq!(requests.len(), 1, "exactly one vision call");
    let request = &requests[0];
    assert_eq!(request.role, Role::Vision);
    assert_eq!(request.system, DESCRIBE_IMAGE);
    assert_eq!(request.user, "what is this?");
    assert_eq!(request.sensitivity, Sensitivity::Sensitive);
    assert_eq!(request.images.len(), 1);
    assert_eq!(request.images[0].mime, "image/png");
    assert_eq!(request.images[0].bytes, b"png-bytes");
    assert_eq!(
        enrichment.images,
        vec![ImageNote {
            sha256: capture.input.files[0].sha256.clone(),
            description: "A red box with a price tag: 25.99.".to_string(),
        }]
    );
    assert_eq!(tb.load(capture.id).await.status, CaptureStatus::Enriched);
}

/// The transcriber fails: the transcript is `None`, the status is still `Enriched`,
/// and the error mentions the failure.
#[tokio::test]
async fn transcriber_failure_is_recorded_not_fatal() {
    let tb = Testbed::new();
    tb.transcriber.fails(ModelError::Unavailable {
        tried: vec!["local-stt is down".to_string()],
        retry_at: None,
        backed_off: true,
    });
    let capture = tb
        .save(
            "",
            Sensitivity::Normal,
            vec![(b"ogg-bytes".as_slice(), "audio/ogg")],
        )
        .await;

    let enrichment = tb.enricher().enrich(capture.id).await.unwrap();

    assert_eq!(enrichment.transcript, None);
    let stored = tb.load(capture.id).await;
    assert_eq!(stored.status, CaptureStatus::Enriched);
    let error = stored.error.expect("the failure is recorded");
    assert!(error.contains("transcription failed"), "got {error}");
    assert!(error.contains("local-stt is down"), "got {error}");
}

/// Duplicate URLs and a trailing period: one fetch.
#[tokio::test]
async fn duplicate_urls_and_trailing_period_fetch_once() {
    let tb = Testbed::new();
    tb.fetcher
        .page("https://dup.example/a", Ok(page("https://dup.example/a")));
    let capture = tb
        .save(
            "see https://dup.example/a. and again https://dup.example/a",
            Sensitivity::Normal,
            Vec::new(),
        )
        .await;

    let enrichment = tb.enricher().enrich(capture.id).await.unwrap();

    assert_eq!(
        tb.fetcher.fetched(),
        vec!["https://dup.example/a".to_string()]
    );
    assert_eq!(enrichment.pages.len(), 1);
}

/// A capture that does not exist is a store `NotFound` error.
#[tokio::test]
async fn missing_capture_is_not_found() {
    let tb = Testbed::new();
    let err = tb.enricher().enrich(CaptureId::new()).await.unwrap_err();
    assert!(matches!(err, EngineError::Store(_)), "got {err:?}");
}

/// Seeds one item of `kind` and `sensitivity`, as a user run, and returns its id.
async fn seed(tb: &Testbed, kind: ItemKind, title: &str, sensitivity: Sensitivity) -> ItemId {
    let mut draft = ItemDraft::new(kind, title);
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
    tb.store
        .apply(set, tb.clock.now())
        .await
        .unwrap()
        .created(0)
        .expect("a create makes an item")
}

/// The transcription hint is seeded with the names of projects,
/// people and intentions — `Normal` items only: the STT endpoint may be external, so a
/// `Sensitive` name never leaves.
#[tokio::test]
async fn the_transcription_hint_is_seeded_with_item_names() {
    let tb = Testbed::new();
    seed(&tb, ItemKind::Person, "Kubernetes", Sensitivity::Normal).await;
    seed(&tb, ItemKind::Project, "Letopis", Sensitivity::Normal).await;
    seed(&tb, ItemKind::Intention, "Buy a drill", Sensitivity::Normal).await;
    seed(
        &tb,
        ItemKind::Person,
        "Secret recipe",
        Sensitivity::Sensitive,
    )
    .await;
    tb.transcriber.says("a transcript");
    let capture = tb
        .save(
            "",
            Sensitivity::Normal,
            vec![(b"ogg-bytes".as_slice(), "audio/ogg")],
        )
        .await;

    tb.enricher().enrich(capture.id).await.unwrap();

    let hints = tb.transcriber.hints();
    assert_eq!(hints.len(), 1);
    for name in ["Kubernetes", "Letopis", "Buy a drill"] {
        assert!(
            hints[0].vocabulary.contains(&name.to_string()),
            "{name} is seeded: {:?}",
            hints[0].vocabulary
        );
    }
    assert!(
        !hints[0].vocabulary.contains(&"Secret recipe".to_string()),
        "a Sensitive name never leaves: {:?}",
        hints[0].vocabulary
    );
}

/// Only projects, people and intentions are seeded — a note or a task
/// title is not a name the STT needs to spell right.
#[tokio::test]
async fn the_hint_seeds_only_project_person_and_intention_names() {
    let tb = Testbed::new();
    seed(&tb, ItemKind::Person, "Kubernetes", Sensitivity::Normal).await;
    seed(&tb, ItemKind::Note, "GoPasta", Sensitivity::Normal).await;
    seed(&tb, ItemKind::Task, "Fix the sink", Sensitivity::Normal).await;
    tb.transcriber.says("a transcript");
    let capture = tb
        .save(
            "",
            Sensitivity::Normal,
            vec![(b"ogg-bytes".as_slice(), "audio/ogg")],
        )
        .await;

    tb.enricher().enrich(capture.id).await.unwrap();

    let hint = &tb.transcriber.hints()[0];
    assert!(
        hint.vocabulary.contains(&"Kubernetes".to_string()),
        "the person is seeded: {:?}",
        hint.vocabulary
    );
    assert!(
        !hint.vocabulary.contains(&"GoPasta".to_string()),
        "a note title is not seeded: {:?}",
        hint.vocabulary
    );
    assert!(
        !hint.vocabulary.contains(&"Fix the sink".to_string()),
        "a task title is not seeded: {:?}",
        hint.vocabulary
    );
}

/// A title carrying an `@` or a URL is noise for the STT hint and is
/// dropped.
#[tokio::test]
async fn the_hint_drops_titles_with_an_at_or_a_url() {
    let tb = Testbed::new();
    seed(&tb, ItemKind::Person, "Kubernetes", Sensitivity::Normal).await;
    seed(
        &tb,
        ItemKind::Person,
        "@kubernetes_bot",
        Sensitivity::Normal,
    )
    .await;
    seed(
        &tb,
        ItemKind::Project,
        "shop https://x.example",
        Sensitivity::Normal,
    )
    .await;
    tb.transcriber.says("a transcript");
    let capture = tb
        .save(
            "",
            Sensitivity::Normal,
            vec![(b"ogg-bytes".as_slice(), "audio/ogg")],
        )
        .await;

    tb.enricher().enrich(capture.id).await.unwrap();

    let hint = &tb.transcriber.hints()[0];
    assert!(
        hint.vocabulary.contains(&"Kubernetes".to_string()),
        "the clean name is seeded: {:?}",
        hint.vocabulary
    );
    assert!(
        !hint.vocabulary.iter().any(|name| name.contains('@')),
        "an @ title is dropped: {:?}",
        hint.vocabulary
    );
    assert!(
        !hint.vocabulary.iter().any(|name| name.contains("http")),
        "a URL title is dropped: {:?}",
        hint.vocabulary
    );
}

/// The title filter matches `://` and `www.`, not the bare
/// substring "http" — "HTTP server" is a name the user says aloud and stays in the
/// hint, while a real link (with `://` or `www.`) is still dropped.
#[tokio::test]
async fn the_hint_keeps_http_server_and_drops_real_links() {
    let tb = Testbed::new();
    seed(&tb, ItemKind::Project, "HTTP server", Sensitivity::Normal).await;
    seed(
        &tb,
        ItemKind::Project,
        "docs at www.x.example",
        Sensitivity::Normal,
    )
    .await;
    seed(
        &tb,
        ItemKind::Project,
        "shop https://x.example",
        Sensitivity::Normal,
    )
    .await;
    tb.transcriber.says("a transcript");
    let capture = tb
        .save(
            "",
            Sensitivity::Normal,
            vec![(b"ogg-bytes".as_slice(), "audio/ogg")],
        )
        .await;

    tb.enricher().enrich(capture.id).await.unwrap();

    let hint = &tb.transcriber.hints()[0];
    assert!(
        hint.vocabulary.contains(&"HTTP server".to_string()),
        "'HTTP server' is a real name, not a URL: {:?}",
        hint.vocabulary
    );
    assert!(
        !hint.vocabulary.iter().any(|name| name.contains("www.")),
        "a www. title is dropped: {:?}",
        hint.vocabulary
    );
    assert!(
        !hint.vocabulary.iter().any(|name| name.contains("://")),
        "a :// URL title is dropped: {:?}",
        hint.vocabulary
    );
}

/// The whole hint is capped (600 chars); the user's word fixes ride
/// last and survive the cap even when the names overflow it.
#[tokio::test]
async fn the_hint_is_capped_and_word_fixes_survive() {
    let tb = Testbed::new();
    // Thirty long names, together well past the 600-char cap.
    for i in 0..30 {
        seed(
            &tb,
            ItemKind::Person,
            &format!("Person number {i:02} with a very long tail"),
            Sensitivity::Normal,
        )
        .await;
    }
    tb.store
        .add_vocabulary(
            &VocabularyEntry {
                heard: "kukur".into(),
                right: "Kubernetes".into(),
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
    tb.transcriber.says("a transcript");
    let capture = tb
        .save(
            "",
            Sensitivity::Normal,
            vec![(b"ogg-bytes".as_slice(), "audio/ogg")],
        )
        .await;

    tb.enricher().enrich(capture.id).await.unwrap();

    let hint = &tb.transcriber.hints()[0];
    let joined = hint.vocabulary.join(", ");
    assert!(
        joined.chars().count() <= 600,
        "the hint is capped at 600 chars, got {}: {joined}",
        joined.chars().count()
    );
    assert!(
        hint.vocabulary.contains(&"Kubernetes".to_string()),
        "the word fix survives the cap: {:?}",
        hint.vocabulary
    );
    assert!(!hint.vocabulary.is_empty(), "the hint is not empty");
}

/// Most used first, and the seeded names stay bounded (at most
/// 30).
#[tokio::test]
async fn the_hint_seeds_most_used_names_first_and_stays_bounded() {
    let tb = Testbed::new();
    let loud = seed(&tb, ItemKind::Intention, "Loud thing", Sensitivity::Normal).await;
    for _ in 0..3 {
        tb.store
            .add_mention(loud, None, tb.clock.now())
            .await
            .unwrap();
    }
    for i in 0..40 {
        seed(
            &tb,
            ItemKind::Intention,
            &format!("Item {i:02}"),
            Sensitivity::Normal,
        )
        .await;
    }
    // Seeded after a clock step, so it is the newest of the never-mentioned ones —
    // inside the cap and right behind the most mentioned.
    tb.clock.advance(jiff::SignedDuration::from_secs(1));
    seed(&tb, ItemKind::Intention, "Quiet thing", Sensitivity::Normal).await;
    tb.transcriber.says("a transcript");
    let capture = tb
        .save(
            "",
            Sensitivity::Normal,
            vec![(b"ogg-bytes".as_slice(), "audio/ogg")],
        )
        .await;

    tb.enricher().enrich(capture.id).await.unwrap();

    let hint = &tb.transcriber.hints()[0];
    assert_eq!(hint.vocabulary.len(), 30, "the cap holds");
    let loud_at = hint
        .vocabulary
        .iter()
        .position(|name| name == "Loud thing")
        .expect("Loud thing is seeded");
    let quiet_at = hint
        .vocabulary
        .iter()
        .position(|name| name == "Quiet thing")
        .expect("Quiet thing is seeded");
    assert!(
        loud_at < quiet_at,
        "most used first: {loud_at} vs {quiet_at} in {:?}",
        hint.vocabulary
    );
}

/// A markdown attachment is read as a document and shows up in the model text.
#[tokio::test]
async fn markdown_attachment_is_read_as_document() {
    let bed = Testbed::new();
    let md = b"# kavl.zz\nA ferry finder for Bulgaria.".to_vec();
    let file = bed
        .files
        .put(&md, "text/markdown", Some("README.md"))
        .await
        .unwrap();
    let capture = bed
        .store
        .save_capture(
            NewCapture {
                source: CaptureSource::Discord,
                kind: CaptureKind::Text,
                raw_text: "I need to finish kavl.zz".to_string(),
                files: vec![file],
                said_at: bed.clock.now(),
                channel: None,
                imported_from: None,
                sensitivity: Sensitivity::Normal,
            },
            bed.clock.now(),
        )
        .await
        .unwrap();

    let enrichment = bed.enricher().enrich(capture.id).await.unwrap();
    assert_eq!(enrichment.documents.len(), 1);
    assert_eq!(enrichment.documents[0].name.as_deref(), Some("README.md"));
    assert_eq!(enrichment.documents[0].mime, "text/markdown");
    assert!(enrichment.documents[0].text.contains("ferry finder"));

    let stored = bed.store.capture(capture.id).await.unwrap().unwrap();
    let text = stored.text_for_model();
    assert!(text.contains("[file README.md]"), "{text}");
    assert!(text.contains("ferry finder"), "{text}");
}

/// Binary/non-text attachments are not read as documents.
#[tokio::test]
async fn binary_mime_is_not_read_as_document() {
    let bed = Testbed::new();
    let pdf = b"%PDF-1.4 fake".to_vec();
    let file = bed
        .files
        .put(&pdf, "application/pdf", Some("spec.pdf"))
        .await
        .unwrap();
    let capture = bed
        .store
        .save_capture(
            NewCapture {
                source: CaptureSource::Discord,
                kind: CaptureKind::Text,
                raw_text: "see attached".to_string(),
                files: vec![file],
                said_at: bed.clock.now(),
                channel: None,
                imported_from: None,
                sensitivity: Sensitivity::Normal,
            },
            bed.clock.now(),
        )
        .await
        .unwrap();

    let enrichment = bed.enricher().enrich(capture.id).await.unwrap();
    assert!(
        enrichment.documents.is_empty(),
        "{:?}",
        enrichment.documents
    );
    let text = bed
        .store
        .capture(capture.id)
        .await
        .unwrap()
        .unwrap()
        .text_for_model();
    assert!(!text.contains("[file"), "{text}");
}

/// A very large text document is capped.
#[tokio::test]
async fn document_text_is_capped() {
    let bed = Testbed::new();
    let big = "a".repeat(20_000);
    let file = bed
        .files
        .put(big.as_bytes(), "text/plain", Some("big.txt"))
        .await
        .unwrap();
    let capture = bed
        .store
        .save_capture(
            NewCapture {
                source: CaptureSource::Discord,
                kind: CaptureKind::Text,
                raw_text: "notes".to_string(),
                files: vec![file],
                said_at: bed.clock.now(),
                channel: None,
                imported_from: None,
                sensitivity: Sensitivity::Normal,
            },
            bed.clock.now(),
        )
        .await
        .unwrap();

    let enrichment = bed.enricher().enrich(capture.id).await.unwrap();
    assert_eq!(enrichment.documents.len(), 1);
    assert_eq!(enrichment.documents[0].text.chars().count(), 12_000);
}

/// Text mimes with parameters are still read as documents.
#[tokio::test]
async fn text_mime_parameters_are_read() {
    let bed = Testbed::new();
    let md = bed
        .files
        .put(b"# hi", "text/markdown; charset=utf-8", Some("README.md"))
        .await
        .unwrap();
    let json = bed
        .files
        .put(
            br#"{"a":1}"#,
            "application/json; charset=utf-8",
            Some("data.json"),
        )
        .await
        .unwrap();
    let capture = bed
        .store
        .save_capture(
            NewCapture {
                source: CaptureSource::Discord,
                kind: CaptureKind::Text,
                raw_text: "see files".to_string(),
                files: vec![md, json],
                said_at: bed.clock.now(),
                channel: None,
                imported_from: None,
                sensitivity: Sensitivity::Normal,
            },
            bed.clock.now(),
        )
        .await
        .unwrap();

    let enrichment = bed.enricher().enrich(capture.id).await.unwrap();
    assert_eq!(enrichment.documents.len(), 2);
    assert_eq!(enrichment.documents[0].name.as_deref(), Some("README.md"));
    assert_eq!(enrichment.documents[1].name.as_deref(), Some("data.json"));
}
