//! The `process_capture` handler against the in-memory store, scripted models and a recording chat.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use async_trait::async_trait;
use common::fakes::FixedAnswer;
use common::{Testbed, process_job, process_job_from};
use jiff::SignedDuration;
use letopis_core::capture::{
    Capture, CaptureKind, CaptureSource, CaptureStatus, FileRef, NewCapture,
};
use letopis_core::change::{RunKind, UndoTarget};
use letopis_core::chat::{ButtonAction, ChannelRef, MessageRef};
use letopis_core::error::{FileError, ModelError, StoreError};
use letopis_core::ids::{CaptureId, TurnId};
use letopis_core::item::Sensitivity;
use letopis_core::job::{Job, JobKind, NewJob};
use letopis_core::model::{Role, TranscribeHint};
use letopis_core::ports::{
    CaptureRepo, ChangeLogRead, Clock, FileStore, ItemQuery, ItemRead, JobQueue, Transcriber,
    TurnRepo,
};
use letopis_core::turn::{Speaker, Turn};
use letopis_engine::answer::Bayun;
use letopis_engine::answer_port::{Answer, Answering};
use letopis_engine::check::{CheckCapture, CheckKind, CheckNote};
use letopis_engine::error::EngineError;
use letopis_engine::process::{
    CheckPayload, DONE_REACTION, FAILED_REACTION, ProcessCapture, WATCHING_REACTION,
};
use letopis_engine::worker::{JobFailure, JobHandler, Worker};
use letopis_testkit::filing::{FilingItem, FilingReply};
use letopis_testkit::{Hook, HookedStore};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The lease used when claiming jobs in tests.
const LEASE: SignedDuration = SignedDuration::from_mins(10);

/// A filing reply that creates one task with a due date and a person.
fn task_reply() -> Value {
    FilingReply::new("capture")
        .item(
            FilingItem::new("task", "Call Ivan about the bike")
                .person("Ivan")
                .due("2026-12-11"),
        )
        .build()
}

/// The full path — a text capture → one receipt sent with an Undo button, the
/// capture `Filed`, and one `check_capture` job queued with the run id.
#[tokio::test]
async fn a_text_capture_is_filed_with_a_receipt_and_a_check_queued() {
    let tb = Testbed::new();
    tb.models.answer_json(Role::QuickPass, task_reply());
    let id = tb
        .save_enriched_capture("remind me to call Ivan about the bike on Friday")
        .await;

    let handler = ProcessCapture::new(tb.deps(), None);
    handler.run(&process_job(id, 1, 5)).await.unwrap();

    assert_eq!(tb.load(id).await.status, CaptureStatus::Filed);

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "exactly one receipt: {sent:?}");
    let receipt = &sent[0];
    assert_eq!(receipt.channel.0, "dm");
    assert!(
        receipt.text.contains("+ person **Ivan**"),
        "{}",
        receipt.text
    );
    assert!(
        receipt
            .text
            .contains("+ task **Call Ivan about the bike** · Fri 11 Dec · for Ivan"),
        "{}",
        receipt.text
    );
    assert_eq!(receipt.buttons.len(), 1);
    let ButtonAction::Undo(UndoTarget::Run(run_id)) = receipt.buttons[0].action else {
        panic!("the receipt has an Undo button: {:?}", receipt.buttons);
    };

    let job = tb
        .store
        .claim(&[JobKind::check_capture()], tb.clock.now(), LEASE)
        .await
        .unwrap()
        .expect("a check_capture job was queued");
    let payload: CheckPayload = serde_json::from_value(job.payload).unwrap();
    assert_eq!(payload.capture, id);
    assert_eq!(payload.run, run_id);
    assert_eq!(job.max_attempts, 3);
}

/// A message that states a life fact (paid/bought/dated) is filed as an item and gets
/// a receipt: the pipeline must keep the fact, not just answer conversationally.
#[tokio::test]
async fn a_stated_payment_is_filed_and_receipted() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture",
            "question": null,
            "items": [{
                "kind": "note",
                "title": "Car insurance paid",
                "details": "Paid 310 euro, renewed till Jan 2028.",
                "person": null,
                "project": null,
                "strength": null,
                "waiting_on": null,
                "waits_for": null,
                "due": null,
                "due_time": null,
                "repeat": null,
                "url": null,
                "price": "310 EUR",
                "topics": []
            }],
            "people": [],
            "projects": [],
            "self": { "name": null, "facts": [] },
            "updates": [],
            "verdicts": [],
            "met": [],
            "preferences": [],
            "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture("paid the car insurance, 310 euro, renewed till Jan 2028")
        .await;

    let handler = ProcessCapture::new(tb.deps(), Some(Arc::new(FixedAnswer("Noted.", &[]))));
    handler.run(&process_job(id, 1, 5)).await.unwrap();

    assert_eq!(tb.load(id).await.status, CaptureStatus::Filed);
    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    assert_eq!(items.len(), 1, "the payment was filed: {items:?}");
    assert_eq!(items[0].title, "Car insurance paid");
    assert_eq!(items[0].price.as_deref(), Some("310 EUR"));

    let sent = tb.chat.sent();
    assert!(
        sent.iter().any(|m| m.text.contains("Car insurance paid")),
        "a receipt was sent: {sent:?}"
    );
}

/// A filing whose reply flags one item sensitive: the stored item is `Sensitive` and the
/// receipt line carries the lock, while the unflagged item's line does not.
#[tokio::test]
async fn a_receipt_locks_the_item_the_filing_made_sensitive() {
    let tb = Testbed::new();
    let note = |title: &str, extra: Value| {
        let mut item = json!({
            "kind": "note", "title": title, "details": null,
            "person": null, "project": null, "strength": null, "waiting_on": null,
            "due": null, "url": null, "price": null, "topics": []
        });
        item.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        item
    };
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [
                note("Blood pressure is high", json!({"sensitive": true})),
                note("Bike tyres are worn", json!({})),
            ],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture("my blood pressure is high and the bike tyres are worn")
        .await;

    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(id, 1, 5))
        .await
        .unwrap();

    let text = tb.chat.sent()[0].text.clone();
    assert!(
        text.contains("+ note **Blood pressure is high** 🔒"),
        "{text}"
    );
    assert!(!text.contains("Bike tyres are worn** 🔒"), "{text}");
    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    let level = |title: &str| items.iter().find(|i| i.title == title).unwrap().sensitivity;
    assert_eq!(level("Blood pressure is high"), Sensitivity::Sensitive);
    assert_eq!(level("Bike tyres are worn"), Sensitivity::Normal);
}

/// A question with a fake `Answering` → the answer is sent and there's no receipt.
#[tokio::test]
async fn a_question_is_answered_and_gets_no_receipt() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "question", "question": "what should I get Maria?",
            "items": [], "people": [], "projects": [], "updates": [],
            "preferences": [], "word_fixes": []
        }),
    );
    let id = tb.save_enriched_capture("what should I get Maria?").await;

    let handler = ProcessCapture::new(tb.deps(), Some(Arc::new(FixedAnswer("a gift card", &[]))));
    handler.run(&process_job(id, 1, 5)).await.unwrap();

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "the answer, no receipt: {sent:?}");
    assert_eq!(sent[0].text, "a gift card");
    assert_eq!(tb.load(id).await.status, CaptureStatus::Filed);
}

/// The images the answer carries travel with the reply.
#[tokio::test]
async fn an_answer_sends_its_images_with_the_reply() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "question", "question": "show me the whiteboard",
            "items": [], "people": [], "projects": [], "updates": [],
            "preferences": [], "word_fixes": []
        }),
    );
    let id = tb.save_enriched_capture("show me the whiteboard").await;
    let answerer = FixedAnswer("here it is", &["sha-a", "sha-b"]);
    let handler = ProcessCapture::new(tb.deps(), Some(Arc::new(answerer)));
    handler.run(&process_job(id, 1, 5)).await.unwrap();

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "the answer, no receipt: {sent:?}");
    assert_eq!(sent[0].text, "here it is");
    assert_eq!(
        sent[0].images,
        vec!["sha-a".to_string(), "sha-b".to_string()],
        "the images travel with the reply"
    );
}

/// Models unavailable (empty script) → `Wait`; the capture stays `Enriched` and nothing is sent.
#[tokio::test]
async fn unavailable_models_wait_and_the_capture_stays_enriched() {
    let tb = Testbed::new();
    let id = tb.save_enriched_capture("remind me to call Ivan").await;

    let handler = ProcessCapture::new(tb.deps(), None);
    let result = handler.run(&process_job(id, 1, 5)).await;

    assert!(matches!(result, Err(JobFailure::Wait(_))), "{result:?}");
    assert_eq!(tb.load(id).await.status, CaptureStatus::Enriched);
    assert!(tb.chat.sent().is_empty());
}

/// Models unavailable even on the last attempt → waits (no attempt burned); a short outage
/// never gives up a capture.
#[tokio::test]
async fn an_outage_on_the_last_attempt_waits() {
    let tb = Testbed::new(); // empty script: every model call is Unavailable
    let id = tb.save_enriched_capture("remind me to call Ivan").await;

    let handler = ProcessCapture::new(tb.deps(), None);
    let result = handler.run(&process_job(id, 5, 5)).await;

    assert!(matches!(result, Err(JobFailure::Wait(_))), "{result:?}");
    let capture = tb.load(id).await;
    assert_eq!(capture.status, CaptureStatus::Enriched);
    assert!(capture.error.is_none(), "no failure recorded");
    assert!(tb.chat.sent().is_empty(), "the owner is not told");
}

/// Running the job twice → the second run does nothing (no second receipt, no
/// second model call).
#[tokio::test]
async fn running_the_job_twice_does_nothing_the_second_time() {
    let tb = Testbed::new();
    tb.models.answer_json(Role::QuickPass, task_reply());
    let id = tb
        .save_enriched_capture("remind me to call Ivan about the bike")
        .await;

    let handler = ProcessCapture::new(tb.deps(), None);
    handler.run(&process_job(id, 1, 5)).await.unwrap();
    handler.run(&process_job(id, 2, 5)).await.unwrap();

    assert_eq!(tb.chat.sent().len(), 1, "no second receipt");
    assert_eq!(
        tb.models.requests_for(Role::QuickPass).len(),
        1,
        "the second run did not file again"
    );
}

/// `BadResponse` on the last attempt → the capture is `Failed` and the user is
/// told. (The quick pass itself tries twice; both replies are invalid here.)
#[tokio::test]
async fn a_bad_reply_on_the_last_attempt_fails_the_capture() {
    let tb = Testbed::new();
    let invalid = json!({
        "intent": "capture", "question": null,
        "items": [{
            "kind": "task", "title": "", "details": null, "person": null, "project": null,
            "strength": null, "waiting_on": null, "due": null, "url": null, "price": null,
            "topics": []
        }],
        "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
    });
    tb.models.answer_json(Role::QuickPass, invalid.clone());
    tb.models.answer_json(Role::QuickPass, invalid);
    let id = tb.save_enriched_capture("something").await;

    let handler = ProcessCapture::new(tb.deps(), None);
    let result = handler.run(&process_job(id, 3, 3)).await;

    assert!(matches!(result, Err(JobFailure::GiveUp(_))), "{result:?}");
    let capture = tb.load(id).await;
    assert_eq!(capture.status, CaptureStatus::Failed);
    assert!(
        capture
            .error
            .as_deref()
            .is_some_and(|e| e.contains("not valid twice")),
        "{:?}",
        capture.error
    );
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0]
            .text
            .starts_with("I saved this but couldn't file it: "),
        "{}",
        sent[0].text
    );
}

/// A store blip on the reload after filing must not lose the receipt or the
/// check — `run` still returns `Ok`, the receipt is sent and `check_capture` is queued.
/// The store: its `capture()` fails on the third call — the reload after the quick pass
/// filed the capture. The calls are: the handler's load at the start, the quick pass's own
/// load, then the reload; everything else delegates to the inner store.
#[tokio::test]
async fn a_store_blip_after_filing_still_sends_the_receipt() {
    let tb = Testbed::new();
    tb.models.answer_json(Role::QuickPass, task_reply());
    let id = tb
        .save_enriched_capture("remind me to call Ivan about the bike")
        .await;

    let capture_calls = Arc::new(AtomicUsize::new(0));
    let store = Arc::new(HookedStore::new(tb.store.clone(), move |name| {
        if name == "capture" {
            let call = capture_calls.fetch_add(1, Ordering::SeqCst) + 1;
            if call == 3 {
                return Hook::Fail(StoreError::Backend("store blip".into()));
            }
        }
        Hook::Pass
    }));
    let mut deps = tb.deps();
    deps.store = store;
    let handler = ProcessCapture::new(deps, None);
    let result = handler.run(&process_job(id, 1, 5)).await;

    assert!(result.is_ok(), "{result:?}");
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "the receipt was still sent: {sent:?}");
    assert!(
        sent[0].text.contains("+ task **Call Ivan about the bike**"),
        "{}",
        sent[0].text
    );
    let job = tb
        .store
        .claim(&[JobKind::check_capture()], tb.clock.now(), LEASE)
        .await
        .unwrap()
        .expect("a check_capture job was queued");
    let payload: CheckPayload = serde_json::from_value(job.payload).unwrap();
    assert_eq!(payload.capture, id);
    assert_eq!(tb.load(id).await.status, CaptureStatus::Filed);
}

/// "What GPU and VRAM?" → "rtx 4070 12gb": the model's own `both` answers
/// the question — the specs are filed AND the answer step runs, the question reaches the
/// answer, and the item filed from the same capture is in the answer's context.
#[tokio::test]
async fn answering_bayuns_question_files_the_specs_and_runs_the_answer() {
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
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "An RTX 4070 with 12GB — stored.", "show": []}),
    );
    let id = tb.save_enriched_capture("rtx 4070 12gb").await;
    let handler = ProcessCapture::new(tb.deps(), Some(Arc::new(Bayun::new(tb.deps()))));
    handler.run(&process_job(id, 1, 5)).await.unwrap();

    let sent = tb.chat.sent();
    assert!(
        sent.iter().any(|m| m.text.contains("RTX 4070 with 12GB")),
        "the answer went out: {sent:?}"
    );
    // The answer step saw the resumed question and the item filed from the capture.
    let request = &tb.models.requests_for(Role::Chat)[0];
    assert!(
        request.user.contains("What GPU and VRAM?"),
        "the resumed question is in the answer's prompt: {}",
        request.user
    );
    assert!(
        request.user.contains("Main PC specs"),
        "the item filed from the capture is in the answer's context: {}",
        request.user
    );
}

/// A file store with one canned audio blob.
struct CannedAudio;

#[async_trait]
impl FileStore for CannedAudio {
    async fn put(
        &self,
        _bytes: &[u8],
        _mime: &str,
        _name: Option<&str>,
    ) -> Result<FileRef, FileError> {
        Ok(FileRef {
            sha256: "audio".to_string(),
            mime: "audio/ogg".to_string(),
            name: None,
            bytes: 3,
            duration_secs: None,
        })
    }

    async fn get(&self, sha256: &str) -> Result<Vec<u8>, FileError> {
        if sha256 == "audio" {
            Ok(b"ogg".to_vec())
        } else {
            Err(FileError::NotFound(sha256.to_string()))
        }
    }
}

/// A transcriber that hears nothing: every transcript is whitespace.
struct SilentTranscriber;

#[async_trait]
impl Transcriber for SilentTranscriber {
    async fn transcribe(
        &self,
        _audio: &[u8],
        _mime: &str,
        _hint: &TranscribeHint,
    ) -> Result<String, ModelError> {
        Ok("   ".to_string())
    }
}

/// A transcriber that is down: every call fails, as during a Whisper outage.
struct FailingTranscriber;

#[async_trait]
impl Transcriber for FailingTranscriber {
    async fn transcribe(
        &self,
        _audio: &[u8],
        _mime: &str,
        _hint: &TranscribeHint,
    ) -> Result<String, ModelError> {
        Err(ModelError::Call(
            "the transcription service is down".to_string(),
        ))
    }
}

/// Saves a voice capture with the canned audio and no text, and returns its id.
async fn save_voice(tb: &Testbed) -> CaptureId {
    save_voice_with_text(tb, "").await
}

/// Saves a voice capture with the canned audio and `text` as typed text, and returns its
/// id.
async fn save_voice_with_text(tb: &Testbed, text: &str) -> CaptureId {
    tb.store
        .save_capture(
            NewCapture {
                source: CaptureSource::Discord,
                kind: CaptureKind::Voice,
                raw_text: text.to_string(),
                files: vec![FileRef {
                    sha256: "audio".to_string(),
                    mime: "audio/ogg".to_string(),
                    name: None,
                    bytes: 3,
                    duration_secs: None,
                }],
                said_at: tb.clock.now(),
                channel: Some("dm".to_string()),
                imported_from: None,
                sensitivity: Sensitivity::Normal,
            },
            tb.clock.now(),
        )
        .await
        .unwrap()
        .id
}

/// A voice message with an empty transcript gets "I couldn't hear
/// anything in that voice message" — no item, no answer, no filing call.
#[tokio::test]
async fn an_empty_voice_message_is_heard_as_nothing() {
    let tb = Testbed::new();
    let mut deps = tb.deps();
    deps.files = Arc::new(CannedAudio);
    deps.transcriber = Arc::new(SilentTranscriber);
    let id = save_voice(&tb).await;
    let handler = ProcessCapture::new(deps, Some(Arc::new(FixedAnswer("should not run", &[]))));

    handler.run(&process_job(id, 1, 5)).await.unwrap();

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "exactly one message: {sent:?}");
    assert_eq!(
        sent[0].text,
        "I couldn't hear anything in that voice message"
    );
    assert_eq!(tb.load(id).await.status, CaptureStatus::Filed);
    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    assert!(items.is_empty(), "no item was filed");
    assert!(
        tb.models.requests_for(Role::QuickPass).is_empty(),
        "the filing step never ran"
    );
}

/// The CLI path (`process_now`) says the same line and files nothing.
#[tokio::test]
async fn the_cli_path_hears_nothing_either() {
    let tb = Testbed::new();
    let mut deps = tb.deps();
    deps.files = Arc::new(CannedAudio);
    deps.transcriber = Arc::new(SilentTranscriber);
    let id = save_voice(&tb).await;
    let handler = ProcessCapture::new(deps, None);

    let report = handler.process_now(id).await.unwrap();

    assert_eq!(
        report.receipt,
        "I couldn't hear anything in that voice message"
    );
    assert_eq!(report.answer, None, "no answer");
    assert_eq!(tb.load(id).await.status, CaptureStatus::Filed);
}

/// A 0.3 s WAV (16 kHz mono 16-bit) for the silence-detection tests.
fn short_wav(seconds: f64) -> Vec<u8> {
    let sample_rate: u32 = 16_000;
    let channels: u16 = 1;
    let bits: u16 = 16;
    let samples = (sample_rate as f64 * seconds) as u32;
    let data_len = samples * u32::from(channels) * u32::from(bits / 8);
    let byte_rate = sample_rate * u32::from(channels) * u32::from(bits / 8);
    let block_align = channels * (bits / 8);
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.resize(out.len() + data_len as usize, 0);
    out
}

/// A file store with one short (0.3 s) WAV audio blob.
struct ShortWavAudio;

#[async_trait]
impl FileStore for ShortWavAudio {
    async fn put(
        &self,
        _bytes: &[u8],
        _mime: &str,
        _name: Option<&str>,
    ) -> Result<FileRef, FileError> {
        Ok(FileRef {
            sha256: "audio".to_string(),
            mime: "audio/wav".to_string(),
            name: None,
            bytes: 3,
            duration_secs: None,
        })
    }

    async fn get(&self, sha256: &str) -> Result<Vec<u8>, FileError> {
        if sha256 == "audio" {
            Ok(short_wav(0.3))
        } else {
            Err(FileError::NotFound(sha256.to_string()))
        }
    }
}

/// A file store with one 2.0 s WAV audio blob.
struct TwoSecondWavAudio;

#[async_trait]
impl FileStore for TwoSecondWavAudio {
    async fn put(
        &self,
        _bytes: &[u8],
        _mime: &str,
        _name: Option<&str>,
    ) -> Result<FileRef, FileError> {
        Ok(FileRef {
            sha256: "audio".to_string(),
            mime: "audio/wav".to_string(),
            name: None,
            bytes: 3,
            duration_secs: None,
        })
    }

    async fn get(&self, sha256: &str) -> Result<Vec<u8>, FileError> {
        if sha256 == "audio" {
            Ok(short_wav(2.0))
        } else {
            Err(FileError::NotFound(sha256.to_string()))
        }
    }
}

/// A transcriber that returns a fixed transcript (a whisper hallucination, in tests).
struct FixedTranscript(&'static str);

#[async_trait]
impl Transcriber for FixedTranscript {
    async fn transcribe(
        &self,
        _audio: &[u8],
        _mime: &str,
        _hint: &TranscribeHint,
    ) -> Result<String, ModelError> {
        Ok(self.0.to_string())
    }
}

/// A 0.3 s voice note whose fake transcript is "Thank you." is a pocket tap, not
/// speech: nothing is filed, nothing is answered, and the heard-nothing reply goes out.
#[tokio::test]
async fn a_short_voice_hallucination_is_heard_as_nothing() {
    let tb = Testbed::new();
    let mut deps = tb.deps();
    deps.files = Arc::new(ShortWavAudio);
    deps.transcriber = Arc::new(FixedTranscript("Thank you."));
    let id = save_voice(&tb).await;
    let handler = ProcessCapture::new(deps, Some(Arc::new(FixedAnswer("should not run", &[]))));

    handler.run(&process_job(id, 1, 5)).await.unwrap();

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "exactly one message: {sent:?}");
    assert_eq!(
        sent[0].text,
        "I couldn't hear anything in that voice message"
    );
    assert_eq!(tb.load(id).await.status, CaptureStatus::Filed);
    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    assert!(items.is_empty(), "no item was filed: {items:?}");
    assert!(
        tb.models.requests_for(Role::QuickPass).is_empty(),
        "the filing step never ran"
    );
}

/// A 2 s voice note transcribed as "Yes." is real speech and must be processed.
#[tokio::test]
async fn a_two_second_yes_is_processed() {
    let tb = Testbed::new();
    let mut deps = tb.deps();
    deps.files = Arc::new(TwoSecondWavAudio);
    deps.transcriber = Arc::new(FixedTranscript("Yes."));
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent":"capture","question":null,
            "items":[{"kind":"note","title":"Yes","details":null,"person":null,"project":null,
            "strength":null,"waiting_on":null,"waits_for":null,"due":null,"due_time":null,
            "repeat":null,"url":null,"price":null,"topics":[]}],
            "people":[],"projects":[],"self":{"name":null,"facts":[]},"updates":[],
            "verdicts":[],"met":[],"preferences":[],"word_fixes":[]
        }),
    );
    let id = save_voice(&tb).await;
    let handler = ProcessCapture::new(deps, None);
    handler.run(&process_job(id, 1, 5)).await.unwrap();

    assert_eq!(tb.load(id).await.status, CaptureStatus::Filed);
    assert!(
        !tb.models.requests_for(Role::QuickPass).is_empty(),
        "the filing step ran"
    );
}

/// Discord's attachment duration is used first: a 0.3 s note with a valid transcript
/// is heard nothing even without parsing audio bytes.
#[tokio::test]
async fn discord_duration_marks_short_voice_as_heard_nothing() {
    let tb = Testbed::new();
    let mut deps = tb.deps();
    deps.files = Arc::new(CannedAudio);
    deps.transcriber = Arc::new(FixedTranscript("Thank you."));
    let id = tb
        .store
        .save_capture(
            NewCapture {
                source: CaptureSource::Discord,
                kind: CaptureKind::Voice,
                raw_text: String::new(),
                files: vec![FileRef {
                    sha256: "audio".to_string(),
                    mime: "audio/ogg".to_string(),
                    name: None,
                    bytes: 3,
                    duration_secs: Some(0.3),
                }],
                said_at: tb.clock.now(),
                channel: Some("dm".to_string()),
                imported_from: None,
                sensitivity: Sensitivity::Normal,
            },
            tb.clock.now(),
        )
        .await
        .unwrap()
        .id;
    let handler = ProcessCapture::new(deps, Some(Arc::new(FixedAnswer("should not run", &[]))));
    handler.run(&process_job(id, 1, 5)).await.unwrap();

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "exactly one message: {sent:?}");
    assert_eq!(
        sent[0].text,
        "I couldn't hear anything in that voice message"
    );
    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    assert!(items.is_empty(), "no item was filed: {items:?}");
}

/// A voice capture whose transcription *failed* is not "couldn't hear
/// anything" — the job retries, the capture is not Filed, and no "couldn't hear"
/// message goes out (a Whisper outage must not silently close a voice note).
#[tokio::test]
async fn a_failed_transcription_is_retried_not_closed() {
    let tb = Testbed::new();
    let mut deps = tb.deps();
    deps.files = Arc::new(CannedAudio);
    deps.transcriber = Arc::new(FailingTranscriber);
    let id = save_voice(&tb).await;
    let handler = ProcessCapture::new(deps, Some(Arc::new(FixedAnswer("should not run", &[]))));

    let result = handler.run(&process_job(id, 1, 5)).await;

    assert!(result.is_err(), "the job is retried, not completed");
    let sent = tb.chat.sent();
    assert!(
        !sent.iter().any(|m| m.text.contains("couldn't hear")),
        "no 'couldn't hear' message went out: {sent:?}"
    );
    assert_ne!(
        tb.load(id).await.status,
        CaptureStatus::Filed,
        "the capture is not marked Filed"
    );
    assert!(
        tb.models.requests_for(Role::QuickPass).is_empty(),
        "the filing step never ran"
    );
}

/// The CLI path reports a failed transcription instead of filing an
/// empty capture or saying "couldn't hear anything".
#[tokio::test]
async fn the_cli_path_reports_a_failed_transcription() {
    let tb = Testbed::new();
    let mut deps = tb.deps();
    deps.files = Arc::new(CannedAudio);
    deps.transcriber = Arc::new(FailingTranscriber);
    let id = save_voice(&tb).await;
    let handler = ProcessCapture::new(deps, None);

    let result = handler.process_now(id).await;

    assert!(result.is_err(), "the CLI reports the transcription failure");
    assert_ne!(
        tb.load(id).await.status,
        CaptureStatus::Filed,
        "the capture is not marked Filed"
    );
}

/// A failing transcriber on the last attempt — the capture is
/// marked `Failed` and exactly one message tells the user, as the quick-pass path does,
/// so a long outage never drops a voice capture without a word.
#[tokio::test]
async fn a_failed_transcription_on_the_last_attempt_fails_and_tells() {
    let tb = Testbed::new();
    let mut deps = tb.deps();
    deps.files = Arc::new(CannedAudio);
    deps.transcriber = Arc::new(FailingTranscriber);
    let id = save_voice(&tb).await;
    let handler = ProcessCapture::new(deps, Some(Arc::new(FixedAnswer("should not run", &[]))));

    let result = handler.run(&process_job(id, 3, 3)).await;

    assert!(
        matches!(result, Err(JobFailure::GiveUp(_))),
        "the job is given up on the last attempt: {result:?}"
    );
    assert_eq!(
        tb.load(id).await.status,
        CaptureStatus::Failed,
        "the capture is marked Failed, not left retrying forever"
    );
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "exactly one message: {sent:?}");
    assert!(
        sent[0].text.contains("the voice transcription failed"),
        "the user is told why: {}",
        sent[0].text
    );
    assert!(
        tb.models.requests_for(Role::QuickPass).is_empty(),
        "the filing step never ran"
    );
}

/// A voice message that also carries typed text — when the
/// transcription fails, the typed text is filed (the whole capture is not retried), and
/// the receipt warns that the voice part could not be transcribed.
#[tokio::test]
async fn a_voice_capture_with_typed_text_files_the_text_when_transcription_fails() {
    let tb = Testbed::new();
    let mut deps = tb.deps();
    deps.files = Arc::new(CannedAudio);
    deps.transcriber = Arc::new(FailingTranscriber);
    let id = save_voice_with_text(&tb, "remind me to call Ivan about the bike").await;
    tb.models.answer_json(Role::QuickPass, task_reply());
    let handler = ProcessCapture::new(deps, None);

    handler.run(&process_job(id, 1, 5)).await.unwrap();

    // The typed text was filed — the quick pass saw it, no retry of the whole capture.
    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    assert!(
        items
            .iter()
            .any(|item| item.kind == letopis_core::item::ItemKind::Task
                && item.title == "Call Ivan about the bike"),
        "the typed text was filed as the task: {items:?}"
    );
    assert_eq!(
        tb.load(id).await.status,
        CaptureStatus::Filed,
        "the capture was filed, not retried or failed"
    );
    // The one receipt warns about the voice part.
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "one message (the receipt): {sent:?}");
    assert!(
        sent[0].text.contains("voice part"),
        "the receipt warns the voice part could not be transcribed: {}",
        sent[0].text
    );
}

/// The check job carries the receipt it folds its fixes into — the
/// message that went out, its text and its buttons.
#[tokio::test]
async fn the_check_job_carries_the_receipt() {
    let tb = Testbed::new();
    tb.models.answer_json(Role::QuickPass, task_reply());
    let id = tb
        .save_enriched_capture("remind me to call Ivan about the bike")
        .await;
    let handler = ProcessCapture::new(tb.deps(), None);
    handler.run(&process_job(id, 1, 5)).await.unwrap();

    let job = tb
        .store
        .claim(&[JobKind::check_capture()], tb.clock.now(), LEASE)
        .await
        .unwrap()
        .expect("a check_capture job was queued");
    let payload: CheckPayload = serde_json::from_value(job.payload).unwrap();
    let receipt = payload.receipt.expect("the receipt rides the payload");
    let sent = tb.chat.sent();
    assert_eq!(receipt.text, sent[0].text);
    assert_eq!(receipt.buttons.len(), sent[0].buttons.len());
    assert_eq!(receipt.message.channel, sent[0].channel);
}

/// A quick-pass reply that files nothing, with the given intent — the shape
/// chitchat and a capture that filed nothing come back as.
fn nothing_reply(intent: &str) -> Value {
    FilingReply::new(intent).build()
}

/// An answering fake that records every question it is asked and answers with
/// fixed text — for tests that watch what reaches the answerer.
struct RecordingAnswer {
    text: &'static str,
    questions: Mutex<Vec<String>>,
}

impl RecordingAnswer {
    fn new(text: &'static str) -> Self {
        Self {
            text,
            questions: Mutex::new(Vec::new()),
        }
    }

    /// Every question asked so far, in order.
    fn questions(&self) -> Vec<String> {
        self.questions.lock().unwrap().clone()
    }
}

#[async_trait]
impl Answering for RecordingAnswer {
    async fn answer(&self, _capture: &Capture, question: &str) -> Result<Answer, EngineError> {
        self.questions.lock().unwrap().push(question.to_string());
        Ok(Answer {
            text: self.text.to_string(),
            images: Vec::new(),
            lines: Vec::new(),
            trace: Vec::new(),
        })
    }
}

/// Saves a CLI text capture with no channel, enriched, and returns its id.
async fn save_cli_capture(tb: &Testbed, text: &str) -> CaptureId {
    let saved = tb
        .store
        .save_capture(
            NewCapture {
                source: CaptureSource::Cli,
                kind: CaptureKind::Text,
                raw_text: text.to_string(),
                files: Vec::new(),
                said_at: tb.clock.now(),
                channel: None,
                imported_from: None,
                sensitivity: Sensitivity::Normal,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
    tb.store
        .set_enrichment(saved.id, &Default::default())
        .await
        .unwrap();
    // `set_enrichment` is status-neutral: the fixture marks the capture
    // `Enriched` itself, as the enrichment step does.
    tb.store
        .set_capture_status(saved.id, CaptureStatus::Enriched, None, tb.clock.now())
        .await
        .unwrap();
    saved.id
}

/// Chitchat files nothing and asks nothing — the reply still goes out:
/// exactly one message, the answerer's text, and the message's own words were
/// the question.
#[tokio::test]
async fn chitchat_gets_a_conversational_reply() {
    let tb = Testbed::new();
    tb.models
        .answer_json(Role::QuickPass, nothing_reply("chitchat"));
    let id = tb.save_enriched_capture("Hello").await;
    let answerer = Arc::new(RecordingAnswer::new("Hey — good to hear from you."));
    let handler = ProcessCapture::new(tb.deps(), Some(answerer.clone()));

    handler.run(&process_job(id, 1, 5)).await.unwrap();

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "exactly one reply: {sent:?}");
    assert_eq!(sent[0].text, "Hey — good to hear from you.");
    assert_eq!(
        answerer.questions(),
        vec!["Hello".to_string()],
        "the message's own text is the question"
    );
    assert!(
        tb.store
            .list_items(&ItemQuery::default())
            .await
            .unwrap()
            .is_empty(),
        "nothing was filed"
    );
}

/// A capture intent that files nothing gets a "nothing filed" receipt and still gets a reply.
#[tokio::test]
async fn a_capture_that_files_nothing_gets_a_reply() {
    let tb = Testbed::new();
    tb.models
        .answer_json(Role::QuickPass, nothing_reply("capture"));
    let id = tb.save_enriched_capture("this is the one I have").await;
    let handler = ProcessCapture::new(
        tb.deps(),
        Some(Arc::new(FixedAnswer("Yes, that's the one.", &[]))),
    );

    handler.run(&process_job(id, 1, 5)).await.unwrap();

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 2, "nothing-filed receipt and reply: {sent:?}");
    assert_eq!(sent[0].text, "nothing filed");
    assert_eq!(sent[1].text, "Yes, that's the one.");
}

/// Nothing filed and nothing that can answer — the fixed line goes out instead.
#[tokio::test]
async fn with_no_answerer_the_fixed_line_goes_out() {
    let tb = Testbed::new();
    tb.models
        .answer_json(Role::QuickPass, nothing_reply("chitchat"));
    let id = tb.save_enriched_capture("thanks!").await;
    let handler = ProcessCapture::new(tb.deps(), None);

    handler.run(&process_job(id, 1, 5)).await.unwrap();

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "one message: {sent:?}");
    assert_eq!(sent[0].text, "Got it — nothing to file there.");
}

/// A normal filing — the receipt goes out and nothing else does: no extra
/// reply on top of it.
#[tokio::test]
async fn a_normal_filing_sends_only_the_receipt() {
    let tb = Testbed::new();
    tb.models.answer_json(Role::QuickPass, task_reply());
    let id = tb
        .save_enriched_capture("remind me to call Ivan about the bike")
        .await;
    let handler = ProcessCapture::new(
        tb.deps(),
        Some(Arc::new(FixedAnswer("should not run", &[]))),
    );

    handler.run(&process_job(id, 1, 5)).await.unwrap();

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "the receipt only: {sent:?}");
    assert!(
        sent[0].text.contains("+ task"),
        "the receipt went out: {}",
        sent[0].text
    );
}

/// A question — exactly one answer, no second reply on top of it, and the
/// answerer was asked the question, not the message's own text again.
#[tokio::test]
async fn a_question_gets_exactly_one_answer() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "question", "question": "what should I get Maria?",
            "items": [], "people": [], "projects": [], "updates": [],
            "preferences": [], "word_fixes": []
        }),
    );
    let id = tb.save_enriched_capture("what should I get Maria?").await;
    let answerer = Arc::new(RecordingAnswer::new("a gift card"));
    let handler = ProcessCapture::new(tb.deps(), Some(answerer.clone()));

    handler.run(&process_job(id, 1, 5)).await.unwrap();

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "exactly one answer: {sent:?}");
    assert_eq!(sent[0].text, "a gift card");
    assert_eq!(
        answerer.questions(),
        vec!["what should I get Maria?".to_string()],
        "the answerer answers the question once"
    );
}

/// A CLI capture (no channel) — nothing goes out, as before.
#[tokio::test]
async fn a_cli_capture_gets_no_reply() {
    let tb = Testbed::new();
    tb.models
        .answer_json(Role::QuickPass, nothing_reply("chitchat"));
    let id = save_cli_capture(&tb, "Hello").await;
    let handler = ProcessCapture::new(
        tb.deps(),
        Some(Arc::new(FixedAnswer("should not run", &[]))),
    );

    handler.run(&process_job(id, 1, 5)).await.unwrap();

    assert!(
        tb.chat.sent().is_empty(),
        "nothing sent to a channel: {:?}",
        tb.chat.sent()
    );
}

/// The user's message carries the watching 👀 while the capture waits; when the
/// job finishes — receipt out here — the 👀 goes and the ✅ comes.
#[tokio::test]
async fn a_finished_job_settles_the_watching_reaction() {
    let tb = Testbed::new();
    tb.models.answer_json(Role::QuickPass, task_reply());
    let id = tb
        .save_enriched_capture("remind me to call Ivan about the bike")
        .await;
    let source = MessageRef {
        channel: ChannelRef("dm".to_string()),
        id: "1001".to_string(),
    };
    let handler = ProcessCapture::new(tb.deps(), None);

    handler
        .run(&process_job_from(id, 1, 5, source))
        .await
        .unwrap();

    assert_eq!(
        tb.chat.unreacts(),
        vec![("1001".to_string(), WATCHING_REACTION.to_string())],
        "the watching reaction is removed"
    );
    assert_eq!(
        tb.chat.reacts(),
        vec![("1001".to_string(), DONE_REACTION.to_string())],
        "the done reaction comes"
    );
}

/// The job gives up after the outage cap: the 👀 goes and the ⚠️ comes, next to
/// the "couldn't file it" message.
#[tokio::test]
async fn a_given_up_job_reacts_warning() {
    let tb = Testbed::new(); // empty script: every model call is Unavailable
    let id = tb.save_enriched_capture("remind me to call Ivan").await;
    tb.clock.advance(SignedDuration::from_hours(25));
    let source = MessageRef {
        channel: ChannelRef("dm".to_string()),
        id: "1001".to_string(),
    };
    let handler = ProcessCapture::new(tb.deps(), None);

    let result = handler.run(&process_job_from(id, 5, 5, source)).await;

    assert!(matches!(result, Err(JobFailure::GiveUp(_))), "{result:?}");
    assert_eq!(
        tb.chat.unreacts(),
        vec![("1001".to_string(), WATCHING_REACTION.to_string())],
        "the watching reaction is removed"
    );
    assert_eq!(
        tb.chat.reacts(),
        vec![("1001".to_string(), FAILED_REACTION.to_string())],
        "the warning reaction comes"
    );
}

/// An outage wait keeps the 👀: while the job waits for the provider, no reaction
/// call happens at all.
#[tokio::test]
async fn an_outage_wait_keeps_the_watching_reaction() {
    let tb = Testbed::new(); // empty script: Unavailable, attempt 1 of 5 → Wait
    let id = tb.save_enriched_capture("remind me to call Ivan").await;
    let source = MessageRef {
        channel: ChannelRef("dm".to_string()),
        id: "1001".to_string(),
    };
    let handler = ProcessCapture::new(tb.deps(), None);

    let result = handler.run(&process_job_from(id, 1, 5, source)).await;

    assert!(matches!(result, Err(JobFailure::Wait(_))), "{result:?}");
    assert!(tb.chat.reacts().is_empty(), "no reaction is added");
    assert!(tb.chat.unreacts().is_empty(), "the 👀 stays");
}

/// A payload without a source — a CLI or import capture, or one queued before
/// the field existed — runs as before and makes no reaction calls.
#[tokio::test]
async fn a_capture_without_a_source_message_gets_no_reactions() {
    let tb = Testbed::new();
    tb.models.answer_json(Role::QuickPass, task_reply());
    let id = tb
        .save_enriched_capture("remind me to call Ivan about the bike")
        .await;
    let handler = ProcessCapture::new(tb.deps(), None);

    handler.run(&process_job(id, 1, 5)).await.unwrap();

    assert!(tb.chat.reacts().is_empty(), "no reaction is added");
    assert!(tb.chat.unreacts().is_empty(), "no reaction is removed");
}

/// A voice question: the answer ends with the heard line — the receipt's own
/// line, reused — so the user sees what Bayun heard. The typed
/// lines carry it too, as the nudge line does: Discord renders the lines.
#[tokio::test]
async fn a_voice_question_answer_carries_the_heard_line() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "question", "question": "what should I get Maria?",
            "items": [], "people": [], "projects": [], "updates": [],
            "preferences": [], "word_fixes": []
        }),
    );
    let id = save_voice(&tb).await;
    tb.add_transcript(id, "what should I get Maria?").await;
    // `add_transcript` no longer moves the status: the voice capture is
    // marked `Enriched` itself, as the enrichment step does, so the handler does
    // not enrich again.
    tb.store
        .set_capture_status(id, CaptureStatus::Enriched, None, tb.clock.now())
        .await
        .unwrap();
    let handler = ProcessCapture::new(tb.deps(), Some(Arc::new(FixedAnswer("a gift card", &[]))));

    handler.run(&process_job(id, 1, 5)).await.unwrap();

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "the answer, no receipt: {sent:?}");
    assert!(
        sent[0].text.ends_with("> what should I get Maria?"),
        "the heard line ends the answer: {}",
        sent[0].text
    );
    assert_eq!(
        sent[0].text, "a gift card\n\n> what should I get Maria?",
        "a blank line, then the quote, after the answer's last line"
    );
    assert!(
        sent[0]
            .lines
            .iter()
            .any(|line| line.text == "> what should I get Maria?"),
        "the typed lines carry the heard line too: {:?}",
        sent[0].lines
    );
}

/// A typed question: no transcript, no heard line — the answer is just the answer.
#[tokio::test]
async fn a_typed_question_answer_has_no_heard_line() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "question", "question": "what should I get Maria?",
            "items": [], "people": [], "projects": [], "updates": [],
            "preferences": [], "word_fixes": []
        }),
    );
    let id = tb.save_enriched_capture("what should I get Maria?").await;
    let handler = ProcessCapture::new(tb.deps(), Some(Arc::new(FixedAnswer("a gift card", &[]))));

    handler.run(&process_job(id, 1, 5)).await.unwrap();

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "the answer: {sent:?}");
    assert_eq!(
        sent[0].text, "a gift card",
        "no heard line on a typed question"
    );
}

/// A voice capture that files and asks: the receipt leads with the heard line and
/// the answer does not repeat it — the line appears exactly once.
#[tokio::test]
async fn the_heard_line_appears_once_when_receipt_and_answer_both_go_out() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "both", "question": "what should I get Maria?",
            "items": [{
                "kind": "note", "title": "Maria likes books", "details": null,
                "person": null, "project": null, "strength": null, "waiting_on": null,
                "due": null, "url": null, "price": null, "topics": []
            }],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = save_voice(&tb).await;
    tb.add_transcript(id, "what should I get Maria?").await;
    // `add_transcript` no longer moves the status: the voice capture is
    // marked `Enriched` itself, as the enrichment step does, so the handler does
    // not enrich again.
    tb.store
        .set_capture_status(id, CaptureStatus::Enriched, None, tb.clock.now())
        .await
        .unwrap();
    let handler = ProcessCapture::new(tb.deps(), Some(Arc::new(FixedAnswer("a gift card", &[]))));

    handler.run(&process_job(id, 1, 5)).await.unwrap();

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 2, "the receipt and the answer: {sent:?}");
    assert!(
        sent[0].text.starts_with("> what should I get Maria?\n\n"),
        "the receipt leads with the heard line: {}",
        sent[0].text
    );
    assert_eq!(sent[1].text, "a gift card", "the answer does not repeat it");
    let with_heard = sent
        .iter()
        .filter(|message| message.text.contains("> what should I get Maria?"))
        .count();
    assert_eq!(
        with_heard, 1,
        "the heard line appears exactly once: {sent:?}"
    );
}

/// `--follow` semantics: the check the filing queued runs inline through
/// the same handler the worker uses — the capture ends `Checked`, the check's fix is
/// applied, and the outcome carries what changed and its question. The queued job then
/// finds the capture already checked: a no-op, no second check call, no second run.
#[tokio::test]
async fn the_follow_check_runs_inline_and_the_queued_job_is_a_no_op() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "task", "title": "Order a pump", "details": null,
                "person": null, "project": null, "strength": null, "waiting_on": null,
                "due": null, "url": null, "price": null, "topics": []
            }],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    tb.models.answer_json(
        Role::Check,
        json!({
            "fixes": [{
                "item": 1, "title": null, "details": "the blue one",
                "remove": false, "why": "the message says blue"
            }],
            "question": "which pump?"
        }),
    );
    let id = save_cli_capture(&tb, "order a pump, the blue one").await;

    // The filing queues the check, and the report carries its payload.
    let report = ProcessCapture::new(tb.deps(), None)
        .process_now(id)
        .await
        .unwrap();
    let payload = report.check.expect("the filing queued a check");

    // The inline check: the capture ends Checked, the fix applied, the outcome reports.
    let outcome = CheckCapture::new(tb.deps()).check(payload).await.unwrap();
    assert_eq!(tb.load(id).await.status, CaptureStatus::Checked);
    assert_eq!(tb.item_titled("Order a pump").await.body, "the blue one");
    assert_eq!(
        outcome.changes,
        vec![CheckNote {
            kind: CheckKind::Corrected,
            title: "Order a pump".to_string()
        }]
    );
    assert_eq!(
        outcome.changes[0].line(),
        "-# check: corrected **Order a pump**",
        "the CLI prints the chat's phrase"
    );
    assert_eq!(outcome.question.as_deref(), Some("which pump?"));

    // The queued job is a no-op: the check is idempotent on a checked capture.
    let job = tb
        .store
        .claim(&[JobKind::check_capture()], tb.clock.now(), LEASE)
        .await
        .unwrap()
        .expect("the check job was queued");
    CheckCapture::new(tb.deps()).run(&job).await.unwrap();
    assert_eq!(
        tb.models.requests_for(Role::Check).len(),
        1,
        "the no-op made no second check call"
    );
    let runs = tb
        .store
        .recent_runs(Some(RunKind::Check), 10)
        .await
        .unwrap();
    assert_eq!(runs.len(), 1, "the no-op recorded no run");
}

/// An auto-filled missing verdict is internal (not a warning receipt).
#[tokio::test]
async fn auto_filled_missing_verdict_sends_no_receipt() {
    let tb = Testbed::new();
    // Create an item so it can appear as a candidate.
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent":"capture","question":null,
            "items":[{"kind":"note","title":"Mira likes tea","details":null,"person":null,"project":null,
            "strength":null,"waiting_on":null,"waits_for":null,"due":null,"due_time":null,"repeat":null,"url":null,"price":null,"topics":[]}],
            "people":[],"projects":[],"self":{"name":null,"facts":[]},"updates":[],"verdicts":[],"met":[],
            "preferences":[],"word_fixes":[]
        }),
    );
    let id1 = tb.save_enriched_capture("Mira likes tea").await;
    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(id1, 1, 5))
        .await
        .unwrap();

    // Model omits verdict for the shown candidate; fill becomes an internal note.
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent":"capture","question":null,
            "items":[],"people":[],"projects":[],"self":{"name":null,"facts":[]},
            "updates":[],"preferences":[],"word_fixes":[]
        }),
    );
    let id2 = tb.save_enriched_capture("Mira likes tea").await;
    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(id2, 1, 5))
        .await
        .unwrap();

    let sent = tb.chat.sent();
    assert!(
        !sent
            .iter()
            .any(|m| m.text.contains("no verdict for number")),
        "auto-filled verdict note must not become a receipt: {sent:?}"
    );
    assert!(
        !sent
            .iter()
            .any(|m| m.text.contains("⚠") && m.text.contains("kept as unrelated")),
        "no auto-verdict warning receipt: {sent:?}"
    );
}

/// A refused rename (target name belongs to another live person) sends a receipt with
/// the warning and leaves both people intact.
#[tokio::test]
async fn a_refused_person_rename_warns_and_keeps_both_people() {
    let tb = Testbed::new();
    // Create Ivan.
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent":"capture","question":null,
            "items":[], "people":[{"name":"Ivan","facts":[],"aliases":[]}], "projects":[],
            "self":{"name":null,"facts":[]},"updates":[],"verdicts":[],"met":[],
            "preferences":[],"word_fixes":[]
        }),
    );
    let id1 = tb.save_enriched_capture("Ivan is my coworker").await;
    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(id1, 1, 5))
        .await
        .unwrap();

    // Create my brother.
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent":"capture","question":null,
            "items":[], "people":[{"name":"my brother","facts":[],"aliases":[]}], "projects":[],
            "self":{"name":null,"facts":[]},"updates":[],"verdicts":[],"met":[],
            "preferences":[],"word_fixes":[]
        }),
    );
    let id2 = tb.save_enriched_capture("my brother likes bikes").await;
    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(id2, 1, 5))
        .await
        .unwrap();

    // Rename whichever is "my brother" to Ivan -> refused (both targeted so order doesn't matter).
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent":"capture","question":null,
            "items":[], "people":[], "projects":[],
            "self":{"name":null,"facts":[]},
            "updates":[{"item":1,"title":"Ivan"}],
            "verdicts":[],"met":[],"preferences":[],"word_fixes":[]
        }),
    );
    let id3 = tb.save_enriched_capture("my brother").await;
    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(id3, 1, 5))
        .await
        .unwrap();

    let sent = tb.chat.sent();
    let last = sent.last().expect("a receipt was sent");
    assert!(
        last.text.contains("already another person's"),
        "warning was sent: {}",
        last.text
    );

    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    let people: Vec<_> = items
        .iter()
        .filter(|i| i.kind == letopis_core::item::ItemKind::Person)
        .collect();
    assert_eq!(people.len(), 2, "both people remain: {people:?}");
}

/// A voice note's word fix shows the original heard/right pair in the receipt.
#[tokio::test]
async fn voice_word_fix_receipt_shows_original_pair() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [],
            "people": [],
            "projects": [{
                "name": "kavl.zz",
                "summary": "A web app for finding ferries in Bulgaria. Finish a basic version before summer."
            }],
            "updates": [],
            "preferences": [],
            "word_fixes": [{"heard": "seasion", "right": "season"}]
        }),
    );
    let earlier = tb.save_enriched_capture("a voice note").await;
    tb.add_transcript(
        earlier,
        "I need to finish a basic version of kavl.zz before the summer seasion so I can launch it.",
    )
    .await;
    let saved = tb
        .store
        .save_capture(
            NewCapture {
                source: CaptureSource::Discord,
                kind: CaptureKind::Voice,
                raw_text: String::new(),
                files: Vec::new(),
                said_at: tb.clock.now(),
                channel: Some("dm".to_string()),
                imported_from: None,
                sensitivity: Sensitivity::Normal,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
    tb.store
        .set_enrichment(
            saved.id,
            &letopis_core::capture::Enrichment {
                transcript: Some("It is season, not seasion.".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    // `set_enrichment` is status-neutral: the voice capture is marked
    // `Enriched` itself, so the handler does not enrich again.
    tb.store
        .set_capture_status(saved.id, CaptureStatus::Enriched, None, tb.clock.now())
        .await
        .unwrap();

    let handler = ProcessCapture::new(tb.deps(), None);
    handler.run(&process_job(saved.id, 1, 5)).await.unwrap();

    let sent = tb.chat.sent();
    let receipt = sent
        .iter()
        .find(|m| m.text.contains("fixed word"))
        .expect("a receipt with fixed word");
    assert!(
        receipt.text.contains("fixed word: seasion → season"),
        "{}",
        receipt.text
    );
    assert!(
        !receipt.text.contains("fixed word: season → season"),
        "{}",
        receipt.text
    );
}

/// A model that refuses / is skip-only (no back-off) is not an outage wait.
struct RefusedModels;

#[async_trait]
impl letopis_core::ports::Models for RefusedModels {
    async fn complete(
        &self,
        _req: letopis_core::model::ModelRequest,
    ) -> Result<letopis_core::model::ModelResponse, ModelError> {
        Err(ModelError::Unavailable {
            tried: vec!["local: local only".into()],
            retry_at: None,
            backed_off: false,
        })
    }
    async fn status(&self) -> Vec<letopis_core::model::ProviderStatus> {
        Vec::new()
    }
}

/// A sensitive capture with no local provider gives up after the attempts, not a wait.
#[tokio::test]
async fn a_sensitive_capture_with_no_local_provider_gives_up() {
    let tb = Testbed::new();
    let id = tb
        .save_capture_with("secret thing", Sensitivity::Sensitive)
        .await;
    tb.store
        .set_enrichment(id, &Default::default())
        .await
        .unwrap();
    let mut deps = tb.deps();
    deps.models = Arc::new(RefusedModels);
    let handler = ProcessCapture::new(deps, None);
    let err = handler.run(&process_job(id, 1, 2)).await.unwrap_err();
    assert!(
        matches!(err, JobFailure::Retry(_)),
        "should retry, not wait: {err:?}"
    );
    let err = handler.run(&process_job(id, 2, 2)).await.unwrap_err();
    assert!(
        matches!(err, JobFailure::GiveUp(_)),
        "expected give up: {err:?}"
    );
    assert_eq!(tb.load(id).await.status, CaptureStatus::Failed);
    let sent = tb.chat.sent();
    assert!(
        sent.iter().any(|m| m.text.contains("couldn't file it")),
        "{sent:?}"
    );
}

/// Outage wait keys are cleared when the job ends successfully.
#[tokio::test]
async fn outage_wait_keys_are_cleared_when_the_capture_is_filed() {
    use letopis_core::ports::KvStore;
    let tb = Testbed::new();
    let id = tb.save_enriched_capture("remind me to call Ivan").await;
    let handler = ProcessCapture::new(tb.deps(), None);
    let job = process_job(id, 1, 5);
    let err = handler.run(&job).await.unwrap_err();
    assert!(matches!(err, JobFailure::Wait(_)));
    tb.clock.advance(SignedDuration::from_mins(6));
    let err = handler.run(&job).await.unwrap_err();
    assert!(matches!(err, JobFailure::Wait(_)));
    let keys = tb.store.kv_keys("outage:").await.unwrap();
    assert!(!keys.is_empty(), "waits should be recorded: {keys:?}");

    tb.models.answer_json(Role::QuickPass, task_reply());
    tb.clock.advance(SignedDuration::from_mins(11));
    handler.run(&job).await.unwrap();
    let keys = tb.store.kv_keys("outage:").await.unwrap();
    assert!(
        keys.is_empty(),
        "keys should be cleared on success: {keys:?}"
    );
}

/// Outage wait keys are cleared when the job gives up.
#[tokio::test]
async fn outage_wait_keys_are_cleared_on_give_up() {
    use letopis_core::ports::KvStore;
    let tb = Testbed::new();
    let id = tb.save_enriched_capture("remind me to call Ivan").await;
    let handler = ProcessCapture::new(tb.deps(), None);
    let job = process_job(id, 1, 5);
    let err = handler.run(&job).await.unwrap_err();
    assert!(matches!(err, JobFailure::Wait(_)));
    tb.clock.advance(SignedDuration::from_hours(25));
    let err = handler.run(&job).await.unwrap_err();
    assert!(matches!(err, JobFailure::GiveUp(_)));
    let keys = tb.store.kv_keys("outage:").await.unwrap();
    assert!(
        keys.is_empty(),
        "keys should be cleared on give-up: {keys:?}"
    );
}

/// A model outage waits, without burning an attempt and without telling the user,
/// then files once the model is back.
#[tokio::test]
async fn an_outage_waits_then_files_without_giving_up() {
    let tb = Testbed::new();
    let id = tb.save_enriched_capture("remind me to call Ivan").await;

    let handler = ProcessCapture::new(tb.deps(), None);
    // No quick-pass answer queued: the scripted model is unavailable.
    let err = handler.run(&process_job(id, 1, 5)).await.unwrap_err();
    let JobFailure::Wait(run_at) = err else {
        panic!("expected a wait, got {err:?}");
    };
    assert_eq!(tb.load(id).await.status, CaptureStatus::Enriched);
    assert!(
        tb.chat.sent().is_empty(),
        "no 'couldn't file' message: {:?}",
        tb.chat.sent()
    );
    assert_eq!(
        run_at,
        tb.clock.now() + SignedDuration::from_mins(5),
        "no retry time means wait a short while"
    );

    tb.models.answer_json(Role::QuickPass, task_reply());
    tb.clock.set(run_at);
    handler.run(&process_job(id, 1, 5)).await.unwrap();
    assert_eq!(tb.load(id).await.status, CaptureStatus::Filed);
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "one receipt, no failure: {sent:?}");
    assert!(sent[0].text.contains("+ task"));
}

/// An outage that lasts past the cap gives up and tells the user.
#[tokio::test]
async fn an_outage_past_the_cap_fails_like_today() {
    let tb = Testbed::new();
    let id = tb.save_enriched_capture("remind me to call Ivan").await;
    tb.clock.advance(SignedDuration::from_hours(25));

    let handler = ProcessCapture::new(tb.deps(), None);
    let err = handler.run(&process_job(id, 1, 5)).await.unwrap_err();
    assert!(
        matches!(err, JobFailure::GiveUp(_)),
        "expected give up: {err:?}"
    );
    assert_eq!(tb.load(id).await.status, CaptureStatus::Failed);
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "the owner is told: {sent:?}");
    assert!(
        sent[0].text.contains("couldn't file it"),
        "{}",
        sent[0].text
    );
}

/// A statement answered conversationally but filed nothing gets a "nothing filed"
/// receipt: the answer must not stand in for a filing silently.
#[tokio::test]
async fn a_statement_filed_as_nothing_gets_a_nothing_filed_receipt() {
    let tb = Testbed::new();
    // Closest reconstruction of the r3 reply: the model answered but filed nothing.
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "both",
            "question": "When was the car insurance renewed until?",
            "items": [],
            "people": [],
            "projects": [],
            "self": { "name": null, "facts": [] },
            "updates": [],
            "verdicts": [],
            "met": [],
            "preferences": [],
            "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture("paid the car insurance, 310 euro, renewed till Jan 2028")
        .await;
    let handler = ProcessCapture::new(
        tb.deps(),
        Some(Arc::new(FixedAnswer(
            "You paid €310 for the car insurance.",
            &[],
        ))),
    );
    handler.run(&process_job(id, 1, 5)).await.unwrap();
    assert_eq!(tb.load(id).await.status, CaptureStatus::Filed);
    let texts: Vec<String> = tb.chat.sent().into_iter().map(|m| m.text).collect();
    assert!(
        texts.iter().any(|t| t.contains("nothing filed")),
        "expected nothing filed receipt: {texts:?}"
    );
}

/// A correction replaces the earlier item instead of leaving two dentist items.
#[tokio::test]
async fn a_dentist_correction_leaves_one_dentist_item() {
    let tb = Testbed::new();
    let _dentist = tb
        .seed(letopis_core::item::ItemKind::Task, "Call the dentist")
        .await;
    // The model updates the old task into the real appointment.
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture",
            "question": null,
            "items": [],
            "people": [],
            "projects": [],
            "self": { "name": null, "facts": [] },
            "updates": [{
                "item": 1,
                "status": null,
                "title": "Dentist appointment",
                "details": "Appointment on 9 Jan at 16:00.",
                "price": null,
                "due": "2027-01-09",
                "due_time": "16:00",
                "repeat": null,
                "waits_for": null
            }],
            "verdicts": [],
            "met": [],
            "preferences": [],
            "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture("No wait, scratch what I said about the dentist. I already have an appointment, it's on the 9th of January at 4.")
        .await;
    let handler = ProcessCapture::new(tb.deps(), None);
    handler.run(&process_job(id, 1, 5)).await.unwrap();
    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    let dentist_items: Vec<_> = items
        .iter()
        .filter(|i| {
            i.title.to_lowercase().contains("dentist") || i.body.to_lowercase().contains("dentist")
        })
        .collect();
    assert_eq!(
        dentist_items.len(),
        1,
        "exactly one dentist item: {dentist_items:?}"
    );
    assert_eq!(dentist_items[0].title, "Dentist appointment");
}

/// Saves a non-Discord capture that still names a conversation channel, enriched.
async fn save_conversation_capture(tb: &Testbed, source: CaptureSource, text: &str) -> CaptureId {
    let saved = tb
        .store
        .save_capture(
            NewCapture {
                source,
                kind: CaptureKind::Text,
                raw_text: text.to_string(),
                files: Vec::new(),
                said_at: tb.clock.now(),
                channel: Some("api:app:session-1".to_string()),
                imported_from: None,
                sensitivity: Sensitivity::Normal,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
    tb.store
        .set_enrichment(saved.id, &Default::default())
        .await
        .unwrap();
    // `set_enrichment` is status-neutral: the fixture marks the capture
    // `Enriched` itself, as the enrichment step does.
    tb.store
        .set_capture_status(saved.id, CaptureStatus::Enriched, None, tb.clock.now())
        .await
        .unwrap();
    saved.id
}

/// Delivery follows the source, not `channel`: a non-chat capture with a conversation channel and
/// a question sends nothing and never reaches the answerer.
#[tokio::test]
async fn a_non_chat_capture_with_a_channel_is_never_answered() {
    for source in [CaptureSource::Cli, CaptureSource::Import] {
        let tb = Testbed::new();
        tb.models.answer_json(
            Role::QuickPass,
            json!({
                "intent": "question", "question": "what should I get Maria?",
                "items": [], "people": [], "projects": [], "updates": [],
                "preferences": [], "word_fixes": []
            }),
        );
        let id = save_conversation_capture(&tb, source, "what should I get Maria?").await;
        let answerer = Arc::new(RecordingAnswer::new("a gift card"));
        let handler = ProcessCapture::new(tb.deps(), Some(answerer.clone()));

        handler.run(&process_job(id, 1, 5)).await.unwrap();

        assert!(
            tb.chat.sent().is_empty(),
            "{source:?}: {:?}",
            tb.chat.sent()
        );
        assert!(answerer.questions().is_empty(), "{source:?}");
        assert_eq!(tb.load(id).await.status, CaptureStatus::Filed);
    }
}

/// The same for a filing: no receipt for a non-chat capture that names a channel.
#[tokio::test]
async fn a_non_chat_capture_with_a_channel_gets_no_receipt() {
    let tb = Testbed::new();
    tb.models.answer_json(Role::QuickPass, task_reply());
    let id = save_conversation_capture(&tb, CaptureSource::Cli, "call Ivan about the bike").await;
    let handler = ProcessCapture::new(tb.deps(), None);

    handler.run(&process_job(id, 1, 5)).await.unwrap();

    assert!(tb.chat.sent().is_empty(), "{:?}", tb.chat.sent());
    assert_eq!(tb.load(id).await.status, CaptureStatus::Filed);
}

/// A session capture whose filing fails on the last attempt leaves no session-turns note
/// behind.
#[tokio::test]
async fn giving_up_drops_the_session_turns_note() {
    use letopis_core::ports::KvStore;
    let tb = Testbed::new();
    let invalid = json!({"intent": "nonsense"});
    tb.models.answer_json(Role::QuickPass, invalid.clone());
    tb.models.answer_json(Role::QuickPass, invalid);
    let id = tb.save_enriched_capture("something").await;
    let key = format!("api:session-turns:{id}");
    tb.store
        .kv_set(&key, &json!({"turns": [TurnId::new()]}))
        .await
        .unwrap();
    let result = ProcessCapture::new(tb.deps(), None)
        .run(&process_job(id, 3, 3))
        .await;
    assert!(matches!(result, Err(JobFailure::GiveUp(_))), "{result:?}");
    assert!(tb.store.kv_get(&key).await.unwrap().is_none());
}

/// The store gave the job up on its last attempt: the capture is marked failed,
/// the user is told, and the ⚠️ replaces the 👀 on the source message.
#[tokio::test]
async fn a_given_up_capture_is_marked_failed_told_and_warned() {
    let tb = Testbed::new();
    let id = tb.save_enriched_capture("something").await;
    let source = MessageRef {
        channel: ChannelRef("dm".to_string()),
        id: "1001".to_string(),
    };
    let handler = ProcessCapture::new(tb.deps(), None);

    handler
        .gave_up(&process_job_from(id, 1, 1, source), "the model is down")
        .await;

    let capture = tb.load(id).await;
    assert_eq!(capture.status, CaptureStatus::Failed);
    assert_eq!(capture.error.as_deref(), Some("the model is down"));
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "the owner is told once: {sent:?}");
    assert_eq!(
        sent[0].text,
        "I saved this but couldn't file it: the model is down"
    );
    assert_eq!(
        tb.chat.unreacts(),
        vec![("1001".to_string(), WATCHING_REACTION.to_string())],
        "the watching reaction goes"
    );
    assert_eq!(
        tb.chat.reacts(),
        vec![("1001".to_string(), FAILED_REACTION.to_string())],
        "the warning reaction comes"
    );
}

/// Giving up on a capture already filed: only the done reaction settles the
/// message — nothing is re-sent and the status stays Filed.
#[tokio::test]
async fn giving_up_on_a_filed_capture_only_settles_done() {
    let tb = Testbed::new();
    tb.models.answer_json(Role::QuickPass, task_reply());
    let id = tb
        .save_enriched_capture("remind me to call Ivan about the bike")
        .await;
    let source = MessageRef {
        channel: ChannelRef("dm".to_string()),
        id: "1001".to_string(),
    };
    let handler = ProcessCapture::new(tb.deps(), None);
    handler
        .run(&process_job_from(id, 1, 5, source.clone()))
        .await
        .unwrap();
    let sent_after_run = tb.chat.sent().len();

    handler
        .gave_up(&process_job_from(id, 1, 1, source), "late")
        .await;

    assert_eq!(tb.load(id).await.status, CaptureStatus::Filed);
    assert_eq!(tb.chat.sent().len(), sent_after_run, "no second message");
    assert_eq!(
        tb.chat.reacts(),
        vec![
            ("1001".to_string(), DONE_REACTION.to_string()),
            ("1001".to_string(), DONE_REACTION.to_string()),
        ],
        "only the done reaction settles, nothing else"
    );
}

/// Giving up on a capture already failed — a timeout hit while `fail` was
/// sending, so the user was told but the reaction never settled: the warning
/// settles it, and no second message goes out.
#[tokio::test]
async fn giving_up_on_a_failed_capture_settles_the_warning() {
    let tb = Testbed::new();
    let invalid = json!({"intent": "nonsense"});
    tb.models.answer_json(Role::QuickPass, invalid.clone());
    tb.models.answer_json(Role::QuickPass, invalid);
    let id = tb.save_enriched_capture("something").await;
    let source = MessageRef {
        channel: ChannelRef("dm".to_string()),
        id: "1001".to_string(),
    };
    let handler = ProcessCapture::new(tb.deps(), None);
    let result = handler
        .run(&process_job_from(id, 3, 3, source.clone()))
        .await;
    assert!(matches!(result, Err(JobFailure::GiveUp(_))), "{result:?}");
    let sent = tb.chat.sent().len();

    handler
        .gave_up(&process_job_from(id, 3, 3, source), "late")
        .await;

    assert_eq!(tb.load(id).await.status, CaptureStatus::Failed);
    assert_eq!(tb.chat.sent().len(), sent, "no second message");
    assert_eq!(
        tb.chat.reacts(),
        vec![
            ("1001".to_string(), FAILED_REACTION.to_string()),
            ("1001".to_string(), FAILED_REACTION.to_string()),
        ],
        "the warning settles the reaction"
    );
}

/// A give-up whose payload is not a capture id, or whose capture cannot be
/// read: logged and dropped — nothing is sent or reacted.
#[tokio::test]
async fn a_gave_up_without_a_readable_capture_does_nothing() {
    let tb = Testbed::new();
    let handler = ProcessCapture::new(tb.deps(), None);
    let bad = Job {
        id: letopis_core::ids::JobId::new(),
        kind: JobKind::process_capture(),
        payload: json!({}),
        attempt: 1,
        max_attempts: 1,
        unique_key: None,
    };
    handler.gave_up(&bad, "boom").await;
    handler
        .gave_up(&process_job(CaptureId::new(), 1, 1), "boom")
        .await;
    assert!(tb.chat.sent().is_empty());
    assert!(tb.chat.reacts().is_empty());
    assert!(tb.chat.unreacts().is_empty());
}

/// The last attempt through the worker: the quick pass fails for good and the
/// handler tells the user itself (`GiveUp`), so the worker's give-up hook does
/// not fire — the user hears it exactly once.
#[tokio::test]
async fn the_owner_is_told_once_when_the_worker_gives_up() {
    let tb = Testbed::new();
    let invalid = json!({
        "intent": "capture", "question": null,
        "items": [{
            "kind": "task", "title": "", "details": null, "person": null, "project": null,
            "strength": null, "waiting_on": null, "due": null, "url": null, "price": null,
            "topics": []
        }],
        "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
    });
    tb.models.answer_json(Role::QuickPass, invalid.clone());
    tb.models.answer_json(Role::QuickPass, invalid);
    let id = tb.save_enriched_capture("something").await;
    let source = MessageRef {
        channel: ChannelRef("dm".to_string()),
        id: "1001".to_string(),
    };
    tb.store
        .enqueue(NewJob {
            kind: JobKind::process_capture(),
            payload: json!({ "capture": id, "source": source }),
            run_at: tb.clock.now(),
            unique_key: None,
            max_attempts: 1,
        })
        .await
        .unwrap();
    let mut worker = Worker::new(tb.deps()).with_timeout(Duration::from_millis(500));
    worker.register(
        JobKind::process_capture(),
        Arc::new(ProcessCapture::new(tb.deps(), None)),
    );

    assert!(worker.run_once().await.unwrap(), "the job ran");

    assert_eq!(tb.load(id).await.status, CaptureStatus::Failed);
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "the owner is told exactly once: {sent:?}");
    assert!(
        sent[0]
            .text
            .starts_with("I saved this but couldn't file it: "),
        "{}",
        sent[0].text
    );
    assert_eq!(
        tb.chat.reacts(),
        vec![("1001".to_string(), FAILED_REACTION.to_string())],
        "the warning reaction comes once"
    );
}

/// A model that never answers: the worker's timeout stops the run, and the
/// give-up hook fails the capture and tells the user — exactly one message
/// and the ⚠️ on the last attempt (max 1).
struct HangingModels;

#[async_trait]
impl letopis_core::ports::Models for HangingModels {
    async fn complete(
        &self,
        _req: letopis_core::model::ModelRequest,
    ) -> Result<letopis_core::model::ModelResponse, ModelError> {
        std::future::pending::<Result<letopis_core::model::ModelResponse, ModelError>>().await
    }
    async fn status(&self) -> Vec<letopis_core::model::ProviderStatus> {
        Vec::new()
    }
}

/// The last attempt through the worker with a short timeout: the model hangs,
/// the run times out, and the give-up fails the capture — one message, one ⚠️.
#[tokio::test]
async fn a_timeout_on_the_last_attempt_fails_the_capture_and_tells_once() {
    let tb = Testbed::new();
    let id = tb.save_enriched_capture("something").await;
    let source = MessageRef {
        channel: ChannelRef("dm".to_string()),
        id: "1001".to_string(),
    };
    tb.store
        .enqueue(NewJob {
            kind: JobKind::process_capture(),
            payload: json!({ "capture": id, "source": source }),
            run_at: tb.clock.now(),
            unique_key: None,
            max_attempts: 1,
        })
        .await
        .unwrap();
    let mut deps = tb.deps();
    deps.models = Arc::new(HangingModels);
    let mut worker = Worker::new(deps.clone()).with_timeout(Duration::from_millis(200));
    worker.register(
        JobKind::process_capture(),
        Arc::new(ProcessCapture::new(deps, None)),
    );

    assert!(worker.run_once().await.unwrap(), "the timed-out job ran");

    assert_eq!(tb.load(id).await.status, CaptureStatus::Failed);
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "the owner is told exactly once: {sent:?}");
    assert!(
        sent[0]
            .text
            .starts_with("I saved this but couldn't file it: "),
        "{}",
        sent[0].text
    );
    assert_eq!(
        tb.chat.reacts(),
        vec![("1001".to_string(), FAILED_REACTION.to_string())],
        "the warning reaction comes once"
    );
}

/// Giving up on a capture already checked: only the done reaction settles —
/// nothing is re-sent and the status stays Checked.
#[tokio::test]
async fn giving_up_on_a_checked_capture_only_settles_done() {
    let tb = Testbed::new();
    let id = tb.save_enriched_capture("something").await;
    tb.store
        .set_capture_status(id, CaptureStatus::Checked, None, tb.clock.now())
        .await
        .unwrap();
    let source = MessageRef {
        channel: ChannelRef("dm".to_string()),
        id: "1001".to_string(),
    };
    let handler = ProcessCapture::new(tb.deps(), None);

    handler
        .gave_up(&process_job_from(id, 1, 1, source), "late")
        .await;

    assert_eq!(tb.load(id).await.status, CaptureStatus::Checked);
    assert!(tb.chat.sent().is_empty(), "no message");
    assert_eq!(
        tb.chat.reacts(),
        vec![("1001".to_string(), DONE_REACTION.to_string())],
        "only the done reaction settles"
    );
}

/// The outage wait key of the job is cleared when the give-up fails the
/// capture: a key set before the call is gone after it.
#[tokio::test]
async fn gave_up_clears_the_outage_wait_key() {
    use letopis_core::ports::KvStore;
    let tb = Testbed::new();
    let id = tb.save_enriched_capture("something").await;
    let job = process_job(id, 1, 1);
    let key = format!("outage:waits:{}", job.id);
    tb.store.kv_set(&key, &json!(1)).await.unwrap();
    let handler = ProcessCapture::new(tb.deps(), None);

    handler.gave_up(&job, "late").await;

    assert!(
        tb.store.kv_get(&key).await.unwrap().is_none(),
        "the outage wait key is gone"
    );
}
