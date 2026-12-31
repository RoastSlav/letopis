//! The voice endpoint's rules: `send` and `status` against the in-memory
//! store, a fake clock and an in-memory file store.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use jiff::{SignedDuration, Timestamp};
use letopis_core::capture::{CaptureKind, CaptureSource, NewCapture};
use letopis_core::chat::ChannelRef;
use letopis_core::ids::CaptureId;
use letopis_core::item::Sensitivity;
use letopis_core::job::JobKind;
use letopis_core::ports::{AppDirection, AppOutbox, CaptureRepo, Clock, JobQueue, NewAppMessage};
use letopis_engine::api_voice::{VoiceError, VoiceMessage, VoiceStatus};
use letopis_engine::deps::Deps;
use std::sync::Arc;

const OWNER: &str = "app:owner";
const LEASE: SignedDuration = SignedDuration::from_mins(10);

/// Deps over the testbed with an in-memory file store in place of the empty one.
fn deps(tb: &Testbed) -> Deps {
    Deps {
        files: Arc::new(common::fakes::MemoryFileStore::default()),
        ..tb.deps()
    }
}

/// One sent recording: bytes, mime, duration.
async fn send(tb: &Testbed, mime: &str, duration: Option<f64>) -> (CaptureId, i64) {
    let deps = deps(tb);
    let (id, after) =
        letopis_engine::api_voice::send(&deps, "desk", b"audio-bytes", mime, duration)
            .await
            .unwrap();
    (id, after)
}

/// Saves one capture straight through the store (no intake), at the clock's time.
async fn save_raw(tb: &Testbed, source: CaptureSource, text: &str) -> CaptureId {
    tb.store
        .save_capture(
            NewCapture {
                source,
                kind: CaptureKind::Voice,
                raw_text: text.to_string(),
                files: Vec::new(),
                said_at: tb.clock.now(),
                channel: Some(OWNER.to_string()),
                imported_from: None,
                sensitivity: Sensitivity::Normal,
            },
            tb.clock.now(),
        )
        .await
        .unwrap()
        .id
}

/// Adds one out-row to the user's channel at `at` and returns its seq.
async fn add_out(tb: &Testbed, text: &str, at: Timestamp) -> i64 {
    tb.store
        .add_app_message(
            NewAppMessage {
                channel: ChannelRef::app("owner"),
                direction: AppDirection::Out,
                text: text.to_string(),
                buttons: Vec::new(),
                lines: Vec::new(),
                images: Vec::new(),
                reply_to: None,
            },
            at,
        )
        .await
        .unwrap()
        .seq
}

/// 1. A send saves an `App` voice capture in the user's channel, with the audio
///    file, its duration, `Normal` sensitivity and a queued job.
#[tokio::test]
async fn send_saves_a_voice_app_capture_in_the_owner_channel() {
    let tb = Testbed::new();
    let (id, after) = send(&tb, "audio/webm;codecs=opus", Some(12.5)).await;
    assert_eq!(after, 0, "a fresh channel starts at 0");
    let capture = tb.store.capture(id).await.unwrap().unwrap();
    assert_eq!(capture.input.source, CaptureSource::App);
    assert_eq!(capture.input.kind, CaptureKind::Voice);
    assert_eq!(capture.input.channel.as_deref(), Some(OWNER));
    assert_eq!(capture.input.sensitivity, Sensitivity::Normal);
    assert_eq!(capture.input.files.len(), 1);
    let file = &capture.input.files[0];
    assert!(file.is_audio(), "the file is audio");
    assert_eq!(file.duration_secs, Some(12.5));
    assert_eq!(file.name.as_deref(), Some("voice-desk.webm"));
    let job = tb
        .store
        .claim(&[JobKind::process_capture()], tb.clock.now(), LEASE)
        .await
        .unwrap();
    let job = job.expect("the job is queued");
    assert_eq!(job.payload["capture"], serde_json::json!(id));
}

/// 2. The send also stores the user's `In` row `(voice message)` in the channel.
#[tokio::test]
async fn send_also_stores_the_in_row() {
    let tb = Testbed::new();
    send(&tb, "audio/webm", None).await;
    let rows = tb.store.app_messages_recent(OWNER, 10).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].direction, AppDirection::In);
    assert_eq!(rows[0].text, "(voice message)");
    assert_eq!(rows[0].channel, ChannelRef::app("owner"));
}

/// 3. An empty recording, one over the limit and a bad duration are refused, and
///    nothing is saved.
#[tokio::test]
async fn send_rejects_empty_and_over_limit_and_bad_duration() {
    let tb = Testbed::new();
    let deps = deps(&tb);
    let empty = letopis_engine::api_voice::send(&deps, "desk", b"", "audio/webm", None)
        .await
        .unwrap_err();
    assert!(matches!(empty, VoiceError::Invalid(_)), "{empty}");
    assert_eq!(empty.to_string(), "the recording is empty");
    let big = vec![0u8; letopis_engine::api_voice::MAX_AUDIO_BYTES + 1];
    let over = letopis_engine::api_voice::send(&deps, "desk", &big, "audio/webm", None)
        .await
        .unwrap_err();
    assert!(matches!(over, VoiceError::Invalid(_)), "{over}");
    for bad in [f64::NAN, -1.0, 601.0] {
        let err = letopis_engine::api_voice::send(&deps, "desk", b"x", "audio/webm", Some(bad))
            .await
            .unwrap_err();
        assert!(matches!(err, VoiceError::Invalid(_)), "{err}");
        assert_eq!(err.to_string(), "duration must be 0 to 600 seconds");
    }
    assert!(
        tb.store
            .recent_captures(Timestamp::UNIX_EPOCH, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

/// 4. The stored file's extension comes from the mime subtype: parameters cut,
///    letters and digits kept, `bin` when nothing is left.
#[tokio::test]
async fn the_extension_comes_from_the_mime_subtype() {
    for (mime, name) in [
        ("audio/webm;codecs=opus", "voice-desk.webm"),
        ("audio/x-weird!", "voice-desk.xweird"),
        ("audio/", "voice-desk.bin"),
    ] {
        let tb = Testbed::new();
        let (id, _) = send(&tb, mime, None).await;
        let capture = tb.store.capture(id).await.unwrap().unwrap();
        assert_eq!(capture.input.files[0].name.as_deref(), Some(name));
    }
}

/// 5. Only `App` captures are read: an `Api` capture and an unknown id are `None`.
#[tokio::test]
async fn status_reads_only_app_captures() {
    let tb = Testbed::new();
    let deps = deps(&tb);
    let api_capture = save_raw(&tb, CaptureSource::Api, "words").await;
    assert!(
        letopis_engine::api_voice::status(&deps, api_capture, 0, true)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        letopis_engine::api_voice::status(&deps, CaptureId::new(), 0, true)
            .await
            .unwrap()
            .is_none()
    );
}

/// 6. The status lists the new out-rows after `after`, oldest first, with the
///    capture pending and no transcript yet; the `In` row is never listed.
#[tokio::test]
async fn status_lists_new_out_rows_after_a_seq() {
    let tb = Testbed::new();
    let deps = deps(&tb);
    let (id, after) = send(&tb, "audio/webm", None).await;
    let first = add_out(&tb, "receipt", tb.clock.now()).await;
    let second = add_out(&tb, "answer", tb.clock.now()).await;
    let status = letopis_engine::api_voice::status(&deps, id, after, true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.status, letopis_core::capture::CaptureStatus::Pending);
    assert_eq!(status.transcript, None);
    assert_eq!(
        status.messages,
        vec![
            VoiceMessage {
                seq: first,
                text: "receipt".to_string()
            },
            VoiceMessage {
                seq: second,
                text: "answer".to_string()
            },
        ]
    );
    assert_eq!(status.seq, second);
    // Polling from the first row shows only what came after it.
    let status = letopis_engine::api_voice::status(&deps, id, first, true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.messages.len(), 1);
    assert_eq!(status.messages[0].text, "answer");
    assert_eq!(status.seq, second);
}

/// 7. An untrusted client gets the status only: no transcript, no messages, and
///    `seq = after`.
#[tokio::test]
async fn an_untrusted_client_gets_status_only() {
    let tb = Testbed::new();
    let deps = deps(&tb);
    let (id, after) = send(&tb, "audio/webm", None).await;
    add_out(&tb, "receipt", tb.clock.now()).await;
    let status = letopis_engine::api_voice::status(&deps, id, after, false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.status, letopis_core::capture::CaptureStatus::Pending);
    assert_eq!(status.transcript, None);
    assert!(status.messages.is_empty());
    assert_eq!(status.seq, after);
}

/// 8. Rows older than the capture are never returned, whatever `after` says: with
///    `after = 0` a trusted client still sees only this capture's own rows.
#[tokio::test]
async fn status_never_returns_rows_older_than_the_capture() {
    let tb = Testbed::new();
    let older = tb
        .clock
        .now()
        .checked_sub(SignedDuration::from_hours(1))
        .unwrap();
    add_out(&tb, "old chat", older).await;
    let (id, _after) = send(&tb, "audio/webm", None).await;
    let newer = add_out(&tb, "receipt", tb.clock.now()).await;
    let deps = deps(&tb);
    let status = letopis_engine::api_voice::status(&deps, id, 0, true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        status.messages,
        vec![VoiceMessage {
            seq: newer,
            text: "receipt".to_string()
        }]
    );
    assert_eq!(status.seq, newer);
}

/// 9. The transcript comes from the enrichment: a trusted client sees it once the
///    job has transcribed, an untrusted one never.
#[tokio::test]
async fn the_transcript_comes_from_the_enrichment() {
    let tb = Testbed::new();
    let deps = deps(&tb);
    let (id, after) = send(&tb, "audio/webm", None).await;
    assert_eq!(
        letopis_engine::api_voice::status(&deps, id, after, true)
            .await
            .unwrap()
            .unwrap()
            .transcript,
        None
    );
    tb.add_transcript(id, "heard you").await;
    let trusted: VoiceStatus = letopis_engine::api_voice::status(&deps, id, after, true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(trusted.transcript.as_deref(), Some("heard you"));
    let untrusted = letopis_engine::api_voice::status(&deps, id, after, false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(untrusted.transcript, None);
}

/// 10. `after` is the conversation's seq read **before** the capture is taken: an
///     out-row before the send makes `after` its seq, and the `In` row lands after it.
#[tokio::test]
async fn after_is_read_before_the_in_row() {
    let tb = Testbed::new();
    let first = add_out(&tb, "old", tb.clock.now()).await;
    let (id, after) = send(&tb, "audio/webm", None).await;
    assert_eq!(after, first, "read before the In row is added");
    let rows = tb.store.app_messages_recent(OWNER, 10).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].seq, first);
    assert_eq!(rows[1].direction, AppDirection::In);
    assert_eq!(rows[1].text, "(voice message)");
    let deps = deps(&tb);
    let status = letopis_engine::api_voice::status(&deps, id, after, true)
        .await
        .unwrap()
        .unwrap();
    assert!(status.messages.is_empty(), "the In row is never listed");
}

/// 11. The status lists at most 20 out-rows, oldest first, and `seq` is the highest
///     kept.
#[tokio::test]
async fn status_lists_at_most_twenty_messages() {
    let tb = Testbed::new();
    let (id, after) = send(&tb, "audio/webm", None).await;
    let mut seqs = Vec::new();
    for i in 0..25 {
        seqs.push(add_out(&tb, &format!("m{i}"), tb.clock.now()).await);
    }
    let deps = deps(&tb);
    let status = letopis_engine::api_voice::status(&deps, id, after, true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.messages.len(), 20);
    assert_eq!(status.messages[0].text, "m0");
    assert_eq!(status.messages[19].text, "m19");
    assert_eq!(status.seq, seqs[19]);
}

/// 12. The lock: the first send is held inside the store while
///     it saves; a second send with the same key and the same body is pending on
///     the lock, not racing past it — when the gate opens, both answer the one
///     pair, and one capture and one `In` row exist.
#[tokio::test]
async fn the_lock_keeps_two_sends_with_one_key_in_order() {
    use letopis_testkit::{Hook, HookedStore};
    let tb = Testbed::new();
    let (started_tx, mut started_rx) = tokio::sync::mpsc::channel(1);
    let (open_tx, open_rx) = tokio::sync::oneshot::channel::<()>();
    let pending = Arc::new(std::sync::Mutex::new(Some(open_rx)));
    let hooked = Arc::new(HookedStore::new(tb.store.clone(), move |name| {
        if name == "app_max_seq"
            && let Some(receiver) = pending.lock().unwrap().take()
        {
            let _ = started_tx.try_send(());
            return Hook::Run(Box::pin(async move {
                let _ = receiver.await;
            }));
        }
        Hook::Pass
    }));
    let mut deps = deps(&tb);
    deps.store = hooked;
    let send = || {
        let deps = deps.clone();
        tokio::spawn(async move {
            letopis_engine::api_voice::send_keyed(
                &deps,
                "desk",
                b"audio-bytes",
                "audio/webm",
                None,
                Some("k1"),
            )
            .await
        })
    };
    let first = send();
    started_rx
        .recv()
        .await
        .expect("the first send reaches the gate");
    let second = send();
    // The second send waits on the lock while the first is held in the store.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(!second.is_finished(), "the second send waits on the lock");
    open_tx.send(()).expect("open the gate");
    let (id1, after1) = first
        .await
        .expect("the first send answers")
        .expect("it saves");
    let (id2, after2) = second
        .await
        .expect("the second send answers")
        .expect("it is the duplicate");
    assert_eq!(id1, id2, "one capture, not two");
    assert_eq!(after1, after2, "the same pair");
    let recent = tb
        .store
        .recent_captures(Timestamp::UNIX_EPOCH, 10)
        .await
        .unwrap();
    assert_eq!(recent.len(), 1, "one capture");
    let rows = tb.store.app_messages_recent("app:owner", 10).await.unwrap();
    assert_eq!(rows.len(), 1, "one In row");
}
