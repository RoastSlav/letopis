//! Intake against the in-memory store, a fake clock and an in-memory file store.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use jiff::{SignedDuration, Timestamp};
use letopis_core::capture::{CaptureKind, CaptureSource, CaptureStatus, NewCapture};
use letopis_core::error::StoreError;
use letopis_core::ids::CaptureId;
use letopis_core::item::Sensitivity;
use letopis_core::job::{CapturePayload, JobKind};
use letopis_core::ports::{CaptureRepo, Clock, JobQueue};
use letopis_engine::deps::Deps;
use letopis_engine::error::EngineError;
use letopis_engine::intake::{Incoming, Intake, Upload};
use letopis_testkit::{FakeClock, Hook, HookedStore, MemoryStore, ScriptedModels};

use std::sync::Arc;

const LEASE: SignedDuration = SignedDuration::from_mins(10);

/// Deps over a fresh store, clock and the given file store.
fn deps(
    store: Arc<MemoryStore>,
    files: Arc<common::fakes::MemoryFileStore>,
    clock: Arc<FakeClock>,
) -> Deps {
    Deps {
        store,
        files,
        models: Arc::new(ScriptedModels::new()),
        transcriber: Arc::new(common::EmptyTranscriber),
        fetcher: Arc::new(common::EmptyPageFetcher),
        clock,
        chat: Arc::new(common::fakes::RefusingChat),
        embedder: None,
        notifier: None,
        home: Vec::new(),
        morning_on_first_message: false,
        morning_at: None,
        quiet_hours: None,
        attention: Default::default(),
    }
}

/// A typed incoming capture.
fn incoming(text: &str, uploads: Vec<Upload>) -> Incoming {
    Incoming {
        source: CaptureSource::Discord,
        text: text.to_string(),
        uploads,
        channel: Some("dm".into()),
        sensitivity: Sensitivity::Normal,
        message: None,
        source_turns: Vec::new(),
    }
}

/// No capture is saved and no job is queued.
async fn assert_nothing_saved(store: &MemoryStore, clock: &FakeClock) {
    let recent = store
        .recent_captures(Timestamp::UNIX_EPOCH, 10)
        .await
        .unwrap();
    assert!(recent.is_empty(), "nothing should be saved");
    let job = store
        .claim(&[JobKind::process_capture()], clock.now(), LEASE)
        .await
        .unwrap();
    assert!(job.is_none(), "nothing should be queued");
}

/// Text is saved with kind `Text` at the clock's time, one job is queued.
#[tokio::test]
async fn text_is_saved_and_process_capture_queued() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let intake = Intake::new(deps(
        store.clone(),
        Arc::new(common::fakes::MemoryFileStore::new()),
        clock.clone(),
    ));
    let now = clock.now();

    let capture = intake
        .take(incoming("call the dentist", Vec::new()))
        .await
        .unwrap();

    assert_eq!(capture.input.kind, CaptureKind::Text);
    assert_eq!(capture.input.said_at, now);
    assert_eq!(capture.saved_at, now);
    assert_eq!(capture.input.raw_text, "call the dentist");
    assert!(store.capture(capture.id).await.unwrap().is_some());

    let job = store
        .claim(&[JobKind::process_capture()], now, LEASE)
        .await
        .unwrap()
        .expect("one job queued");
    assert_eq!(
        job.payload,
        serde_json::json!({ "capture": capture.id, "source": null }),
        "the payload carries the capture and the (absent) source message"
    );
    assert_eq!(job.max_attempts, 5);
    assert!(
        store
            .claim(&[JobKind::process_capture()], now, LEASE)
            .await
            .unwrap()
            .is_none(),
        "only one job"
    );
}

/// An audio upload makes the capture `Voice`; the file is stored and listed.
#[tokio::test]
async fn audio_upload_makes_voice_and_stores_the_file() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let files = Arc::new(common::fakes::MemoryFileStore::new());
    let intake = Intake::new(deps(store, files.clone(), clock));

    let capture = intake
        .take(incoming(
            "",
            vec![Upload {
                bytes: b"ogg-bytes".to_vec(),
                mime: "audio/ogg".into(),
                name: Some("PTT-note.ogg".into()),
                duration_secs: None,
            }],
        ))
        .await
        .unwrap();

    assert_eq!(capture.input.kind, CaptureKind::Voice);
    assert_eq!(capture.input.files.len(), 1);
    let file = &capture.input.files[0];
    assert!(file.is_audio());
    assert_eq!(file.name.as_deref(), Some("PTT-note.ogg"));
    assert_eq!(file.bytes, 9);
    assert_eq!(
        files.bytes(&file.sha256).as_deref(),
        Some(&b"ogg-bytes"[..]),
        "the file is in the store"
    );
}

/// An image with text makes the capture `Image`.
#[tokio::test]
async fn image_with_text_makes_image() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let intake = Intake::new(deps(
        store,
        Arc::new(common::fakes::MemoryFileStore::new()),
        clock,
    ));

    let capture = intake
        .take(incoming(
            "look at this",
            vec![Upload {
                bytes: b"png-bytes".to_vec(),
                mime: "image/png".into(),
                name: None,
                duration_secs: None,
            }],
        ))
        .await
        .unwrap();

    assert_eq!(capture.input.kind, CaptureKind::Image);
    assert_eq!(capture.input.raw_text, "look at this");
    assert_eq!(capture.input.files.len(), 1);
}

/// No text and no uploads is `Invalid`, and nothing is saved or queued.
#[tokio::test]
async fn empty_capture_is_invalid_and_saves_nothing() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let files = Arc::new(common::fakes::MemoryFileStore::new());
    let intake = Intake::new(deps(store.clone(), files.clone(), clock.clone()));

    let err = intake.take(incoming("   ", Vec::new())).await.unwrap_err();
    assert!(matches!(err, EngineError::Invalid(_)), "got {err:?}");
    assert_eq!(files.len(), 0);
    assert_nothing_saved(&store, &clock).await;
}

/// A failing file store stops the intake before anything is saved.
#[tokio::test]
async fn file_store_failure_saves_no_capture() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let files = Arc::new(common::fakes::MemoryFileStore::new());
    let intake = Intake::new(deps(store.clone(), files.clone(), clock.clone()));
    files.fail();

    let err = intake
        .take(incoming(
            "",
            vec![Upload {
                bytes: b"ogg-bytes".to_vec(),
                mime: "audio/ogg".into(),
                name: None,
                duration_secs: None,
            }],
        ))
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::File(_)), "got {err:?}");
    assert_nothing_saved(&store, &clock).await;
}

/// When the queued save fails, the note of the session turns is not left behind:
/// capture, note and job are one write, so the failure leaves no trace.
#[tokio::test]
async fn an_enqueue_failure_leaves_no_session_turns_note() {
    use letopis_core::ports::KvStore;
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let files = Arc::new(common::fakes::MemoryFileStore::default());
    let mut d = deps(store.clone(), files, clock);
    d.store = Arc::new(HookedStore::new(store.clone(), |name| {
        if name == "save_capture_queued" {
            return Hook::Fail(StoreError::Backend("store blip".into()));
        }
        Hook::Pass
    }));
    let mut item = incoming("hello", Vec::new());
    item.source_turns = vec![letopis_core::ids::TurnId::new()];
    assert!(Intake::new(d).take(item).await.is_err());
    assert!(
        store
            .kv_keys("api:session-turns:")
            .await
            .unwrap()
            .is_empty()
    );
}

/// `enqueue` is no longer on the capture's path (the capture and its job are
/// one write), so a failure hooked there changes nothing: `take` still succeeds and
/// the capture has its job. It would fail if `take` queued through
/// `enqueue` and the failure dropped the capture's only job.
#[tokio::test]
async fn a_failing_enqueue_is_not_on_the_capture_path_any_more() {
    use letopis_core::capture::capture_job_key;
    use letopis_core::ports::JobQueue;
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let files = Arc::new(common::fakes::MemoryFileStore::default());
    let mut d = deps(store.clone(), files, clock);
    d.store = Arc::new(HookedStore::new(store.clone(), |name| {
        if name == "enqueue" {
            return Hook::Fail(StoreError::Backend("store blip".into()));
        }
        Hook::Pass
    }));
    let capture = Intake::new(d)
        .take(incoming("hello", Vec::new()))
        .await
        .expect("the capture path never calls enqueue");
    assert!(store.capture(capture.id).await.unwrap().is_some());
    assert!(
        store.seen(&capture_job_key(capture.id)).await.unwrap(),
        "the capture's job went in with it"
    );
}

/// Saves a pending capture with no job at all — a capture left behind:
/// said at `said_at`, saved at `saved_at`.
async fn seed_pending(
    store: &MemoryStore,
    text: &str,
    said_at: Timestamp,
    saved_at: Timestamp,
) -> CaptureId {
    store
        .save_capture(
            NewCapture {
                source: CaptureSource::Cli,
                kind: CaptureKind::Text,
                raw_text: text.to_string(),
                files: Vec::new(),
                said_at,
                channel: None,
                imported_from: None,
                sensitivity: Sensitivity::Normal,
            },
            saved_at,
        )
        .await
        .unwrap()
        .id
}

/// Reading the left-behind list changes nothing: the read queues no
/// job and moves no status — the user sees first what would be filed.
#[tokio::test]
async fn reading_the_left_behind_list_changes_nothing() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let saved = seed_pending(&store, "left behind", clock.now(), clock.now()).await;

    let found = store.unprocessed_captures(u32::MAX).await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, saved);
    assert!(
        !store
            .seen(&letopis_core::capture::capture_job_key(saved))
            .await
            .unwrap(),
        "the read queued no job"
    );
    assert_eq!(
        store.capture(saved).await.unwrap().unwrap().status,
        CaptureStatus::Pending,
        "the read moved no status"
    );
}

/// `--queue`: the engine's queueing puts each left-behind capture's
/// job in exactly once — the capture's own key, so a second run queues nothing;
/// the job carries the capture and no source message, with the intake's
/// attempts. The receipt and answer still go to the capture's channel; only the
/// reaction does not. The claims come back oldest first, unsorted: the fresh
/// capture is saved first, so the save order is the opposite of the age order.
#[tokio::test]
async fn queue_unprocessed_queues_each_left_behind_capture_once() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let now = clock.now();
    let intake = Intake::new(deps(
        store.clone(),
        Arc::new(common::fakes::MemoryFileStore::default()),
        clock,
    ));
    // Seeded newest first, so the insertion order is the opposite of the age
    // order: the claims come back oldest first without any sorting here — the
    // queue's order is the age order, not the save order.
    let fresh = seed_pending(&store, "the fresh one", now, now).await;
    let old = seed_pending(
        &store,
        "the old one",
        now.saturating_sub(SignedDuration::from_hours(1))
            .unwrap_or(now),
        now,
    )
    .await;

    assert_eq!(intake.queue_unprocessed(now).await.unwrap(), 2);
    let mut claimed: Vec<CaptureId> = Vec::new();
    for _ in 0..2 {
        let job = store
            .claim(&[JobKind::process_capture()], now, LEASE)
            .await
            .unwrap()
            .expect("a job is claimable");
        let payload: CapturePayload = serde_json::from_value(job.payload).unwrap();
        assert_eq!(payload.source, None, "no source message rides along");
        assert_eq!(job.max_attempts, 5, "the intake's attempts");
        claimed.push(payload.capture);
    }
    assert_eq!(
        claimed,
        vec![old, fresh],
        "oldest first, unsorted: the save order is the opposite"
    );
    // A second run queues nothing: the keys are the captures' own and the jobs
    // are queued, so the queue's key check refuses them.
    assert_eq!(intake.queue_unprocessed(now).await.unwrap(), 0);
    assert!(
        store
            .claim(&[JobKind::process_capture()], now, LEASE)
            .await
            .unwrap()
            .is_none(),
        "nothing new to claim"
    );
}
