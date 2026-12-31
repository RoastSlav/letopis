//! Contract: captures.

use super::FullStore;
use crate::fixtures::{text_capture, ts};
use letopis_core::capture::{CaptureStatus, Enrichment, ImageNote};
use letopis_core::error::FetchError;
use letopis_core::web_page::{LinkPage, Page};

/// Saved captures come back as they were saved, pending.
pub async fn save_and_get(s: &impl FullStore) {
    let input = text_capture("Maria loves matcha", ts("2026-12-08T09:00:00Z"));
    let saved = s
        .save_capture(input.clone(), ts("2026-12-08T09:00:01Z"))
        .await
        .unwrap();
    assert_eq!(saved.input, input);
    assert_eq!(saved.status, CaptureStatus::Pending);
    assert_eq!(saved.saved_at, ts("2026-12-08T09:00:01Z"));
    let got = s.capture(saved.id).await.unwrap().expect("saved capture");
    assert_eq!(got, saved);
    assert!(
        s.capture(letopis_core::CaptureId::new())
            .await
            .unwrap()
            .is_none()
    );
}

/// Enrichment is stored whole and leaves the status alone; status changes keep errors.
pub async fn enrichment_and_status(s: &impl FullStore) {
    let c = s
        .save_capture(
            text_capture("look", ts("2026-12-08T09:00:00Z")),
            ts("2026-12-08T09:00:00Z"),
        )
        .await
        .unwrap();
    let e = Enrichment {
        transcript: Some("heard this".into()),
        pages: vec![
            LinkPage::Fetched(Page {
                url: "https://a.example".into(),
                final_url: "https://a.example/".into(),
                title: Some("A".into()),
                description: None,
                site: None,
                price: None,
                brand: None,
                specs: Some("RAM: 8 GB".into()),
                text: Some("text".into()),
            }),
            LinkPage::Failed {
                url: "https://b.example".into(),
                error: FetchError::Blocked { status: 429 },
            },
        ],
        images: vec![ImageNote {
            sha256: "ab".repeat(32),
            description: "a rack".into(),
        }],
        documents: vec![letopis_core::capture::DocumentText {
            name: Some("README.md".into()),
            mime: "text/markdown".into(),
            text: "# kavl.zz\nA ferry finder.".into(),
            sha256: "cd".repeat(32),
        }],
    };
    s.set_enrichment(c.id, &e).await.unwrap();
    let got = s.capture(c.id).await.unwrap().unwrap();
    assert_eq!(got.enrichment, e);
    assert_eq!(
        got.status,
        CaptureStatus::Pending,
        "enrichment leaves the status alone"
    );
    assert_eq!(
        got.input, c.input,
        "enrichment never changes what was saved"
    );

    s.set_capture_status(
        c.id,
        CaptureStatus::Failed,
        Some("model down".into()),
        ts("2026-12-08T09:01:00Z"),
    )
    .await
    .unwrap();
    let got = s.capture(c.id).await.unwrap().unwrap();
    assert_eq!(got.status, CaptureStatus::Failed);
    assert_eq!(got.error.as_deref(), Some("model down"));
    assert_eq!(got.processed_at, Some(ts("2026-12-08T09:01:00Z")));

    s.set_capture_status(c.id, CaptureStatus::Filed, None, ts("2026-12-08T09:02:00Z"))
        .await
        .unwrap();
    let got = s.capture(c.id).await.unwrap().unwrap();
    assert_eq!(got.status, CaptureStatus::Filed);
    assert_eq!(got.error, None);
}

/// `recent` lists by `said_at`, newest first, from `since`, at most `limit`.
pub async fn recent_is_newest_first_and_bounded(s: &impl FullStore) {
    for (i, t) in [
        "2026-12-01T10:00:00Z",
        "2026-12-07T10:00:00Z",
        "2026-12-08T10:00:00Z",
    ]
    .into_iter()
    .enumerate()
    {
        s.save_capture(text_capture(&format!("m{i}"), ts(t)), ts(t))
            .await
            .unwrap();
    }
    let r = s
        .recent_captures(ts("2026-12-05T00:00:00Z"), 10)
        .await
        .unwrap();
    let texts: Vec<_> = r.iter().map(|c| c.input.raw_text.as_str()).collect();
    assert_eq!(texts, ["m2", "m1"]);
    let r = s
        .recent_captures(ts("2026-11-01T00:00:00Z"), 1)
        .await
        .unwrap();
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].input.raw_text, "m2");
}

/// `captures_saved_since` lists by `saved_at`, not `said_at`: a capture
/// said before the watermark but saved after it is in, and the said-time listing misses
/// it. Newest saved first, bounded by `limit`.
pub async fn saved_since_filters_by_save_time(s: &impl FullStore) {
    // Said 2026-12-01 (before the watermark), saved 2026-12-08 (after it).
    s.save_capture(
        text_capture("delayed", ts("2026-12-01T10:00:00Z")),
        ts("2026-12-08T10:00:00Z"),
    )
    .await
    .unwrap();
    // Said 2026-12-08 (after), saved 2026-12-01 (before the watermark).
    s.save_capture(
        text_capture("early-saved", ts("2026-12-08T10:00:00Z")),
        ts("2026-12-01T09:00:00Z"),
    )
    .await
    .unwrap();
    let since = ts("2026-12-05T00:00:00Z");
    let by_saved = s.captures_saved_since(since, 10).await.unwrap();
    let texts: Vec<_> = by_saved.iter().map(|c| c.input.raw_text.as_str()).collect();
    assert_eq!(
        texts,
        ["delayed"],
        "the save-time filter uses saved_at, not said_at"
    );
    // The said-time listing misses the delayed capture (said before the watermark),
    // which is exactly what the save-time listing corrects for the wake gate.
    let by_said = s.recent_captures(since, 10).await.unwrap();
    assert!(
        !by_said.iter().any(|c| c.input.raw_text == "delayed"),
        "recent_captures filters by said_at and misses the delayed capture: {:?}",
        by_said
            .iter()
            .map(|c| c.input.raw_text.as_str())
            .collect::<Vec<_>>()
    );
    // The limit bounds the saved-time listing too.
    let bounded = s
        .captures_saved_since(ts("2026-11-01T00:00:00Z"), 1)
        .await
        .unwrap();
    assert_eq!(bounded.len(), 1);
}

/// A file's Discord-provided duration survives save/get (and None stays None).
pub async fn file_duration_round_trips(s: &impl FullStore) {
    use letopis_core::capture::{CaptureKind, CaptureSource, FileRef, NewCapture};
    use letopis_core::item::Sensitivity;

    let input = NewCapture {
        source: CaptureSource::Discord,
        kind: CaptureKind::Voice,
        raw_text: String::new(),
        files: vec![
            FileRef {
                sha256: "a".repeat(64),
                mime: "audio/ogg".to_string(),
                name: Some("voice.ogg".to_string()),
                bytes: 123,
                duration_secs: Some(0.3),
            },
            FileRef {
                sha256: "b".repeat(64),
                mime: "audio/ogg".to_string(),
                name: Some("voice2.ogg".to_string()),
                bytes: 456,
                duration_secs: None,
            },
        ],
        said_at: ts("2026-12-08T09:00:00Z"),
        channel: Some("dm".into()),
        imported_from: None,
        sensitivity: Sensitivity::Normal,
    };
    let saved = s
        .save_capture(input, ts("2026-12-08T09:00:01Z"))
        .await
        .unwrap();
    let got = s.capture(saved.id).await.unwrap().expect("saved capture");
    assert_eq!(got.input.files[0].duration_secs, Some(0.3));
    assert_eq!(got.input.files[1].duration_secs, None);
}

/// Captures from assistant apps (`Api`, `ApiNote`) save and come back with their conversation
/// channel; needs the migration that widens the source check.
pub async fn api_sources_round_trip(s: &impl FullStore) {
    use letopis_core::capture::CaptureSource;

    for (source, text) in [
        (CaptureSource::Api, "remember I like matcha"),
        (CaptureSource::ApiNote, "the owner prefers short answers"),
    ] {
        let mut input = text_capture(text, ts("2026-12-08T09:00:00Z"));
        input.source = source;
        input.channel = Some("api:hermes:s1".into());
        let saved = s
            .save_capture(input.clone(), ts("2026-12-08T09:00:01Z"))
            .await
            .unwrap();
        let got = s.capture(saved.id).await.unwrap().expect("saved capture");
        assert_eq!(got.input, input);
    }
}

/// A `Sensitive` capture is stored and reads back `Sensitive` (the stored value is `sensitive`).
pub async fn sensitive_capture_round_trips(s: &impl FullStore) {
    use letopis_core::item::Sensitivity;

    let mut input = text_capture("my medical result", ts("2026-12-08T09:00:00Z"));
    input.sensitivity = Sensitivity::Sensitive;
    let saved = s
        .save_capture(input, ts("2026-12-08T09:00:01Z"))
        .await
        .unwrap();
    let got = s.capture(saved.id).await.unwrap().expect("saved capture");
    assert_eq!(got.input.sensitivity, Sensitivity::Sensitive);
}

/// A Telegram capture saves and comes back with its `telegram:<chat>` channel, and a reply
/// goes to that channel; needs the migration that widens the source check.
pub async fn telegram_source_round_trips(s: &impl FullStore) {
    use letopis_core::capture::CaptureSource;

    let mut input = text_capture("buy bread", ts("2026-12-08T09:00:00Z"));
    input.source = CaptureSource::Telegram;
    input.channel = Some("telegram:42".into());
    let saved = s
        .save_capture(input.clone(), ts("2026-12-08T09:00:01Z"))
        .await
        .unwrap();
    let got = s.capture(saved.id).await.unwrap().expect("saved capture");
    assert_eq!(got.input, input);
    assert_eq!(got.reply_channel(), Some("telegram:42"));
}

/// An app capture (the web chat) saves and comes back with its `app:<session>` channel, and a
/// reply goes back to that channel; needs the migration that widens the source check.
pub async fn app_source_round_trips(s: &impl FullStore) {
    use letopis_core::capture::CaptureSource;

    let mut input = text_capture("buy bread", ts("2026-12-08T09:00:00Z"));
    input.source = CaptureSource::App;
    input.channel = Some("app:owner".into());
    let saved = s
        .save_capture(input.clone(), ts("2026-12-08T09:00:01Z"))
        .await
        .unwrap();
    let got = s.capture(saved.id).await.unwrap().expect("saved capture");
    assert_eq!(got.input, input);
    assert_eq!(got.reply_channel(), Some("app:owner"));
}

/// A plugin capture saves and comes back with its `plugin:<name>` channel and sensitivity,
/// and gets no reply channel; needs the migration that widens the source check.
pub async fn plugin_source_round_trips(s: &impl FullStore) {
    use letopis_core::capture::CaptureSource;
    use letopis_core::item::Sensitivity;

    let mut input = text_capture("a bank notice", ts("2026-12-08T09:00:00Z"));
    input.source = CaptureSource::Plugin;
    input.channel = Some("plugin:echo".into());
    input.sensitivity = Sensitivity::Sensitive;
    let saved = s
        .save_capture(input.clone(), ts("2026-12-08T09:00:01Z"))
        .await
        .unwrap();
    let got = s.capture(saved.id).await.unwrap().expect("saved capture");
    assert_eq!(got.input, input);
    assert_eq!(got.reply_channel(), None);
}

/// A queued capture has its job and its note in the same write: the capture
/// comes back pending with its file row, the source-turns note sits under the
/// capture's own key, the job's unique key is seen, and the job — running at its own
/// `run_at`, not at the save time, and carrying the source message — claims with the
/// capture's payload. The keys are the capture's own fresh ids, so the setup cannot
/// give the expected values another way — nothing else in the store knows them.
pub async fn a_queued_capture_has_its_job_and_note(s: &impl FullStore) {
    use letopis_core::capture::{FileRef, capture_job_key, source_turns_key};
    use letopis_core::chat::{ChannelRef, MessageRef};
    use letopis_core::job::{CapturePayload, JobKind};
    use letopis_core::ports::CaptureJob;

    let turns = serde_json::json!({"turns": [letopis_core::ids::TurnId::new()]});
    let source = MessageRef {
        channel: ChannelRef("5001".to_string()),
        id: "1001".to_string(),
    };
    let mut input = text_capture("remember the matcha", ts("2026-12-08T09:00:00Z"));
    input.files = vec![FileRef {
        sha256: "a".repeat(64),
        mime: "audio/ogg".to_string(),
        name: Some("voice.ogg".to_string()),
        bytes: 123,
        duration_secs: Some(0.3),
    }];
    let run_at = ts("2026-12-08T09:00:30Z");
    let saved = s
        .save_capture_queued(
            input.clone(),
            ts("2026-12-08T09:00:01Z"),
            CaptureJob {
                source: Some(source.clone()),
                source_turns: Some(turns.clone()),
                run_at,
                max_attempts: 3,
            },
        )
        .await
        .unwrap();
    let got = s.capture(saved.id).await.unwrap().expect("saved capture");
    assert_eq!(got, saved, "the capture reads back as it was saved");
    assert_eq!(got.status, CaptureStatus::Pending);
    assert_eq!(got.input.files, input.files, "the file row went in with it");
    assert_eq!(
        s.kv_get(&source_turns_key(saved.id)).await.unwrap(),
        Some(turns),
        "the source-turns note went in with the capture"
    );
    let key = capture_job_key(saved.id);
    assert!(s.seen(&key).await.unwrap(), "the job's unique key is seen");
    // The job runs at its own `run_at`, after the save: a claim before it takes
    // nothing.
    assert!(
        s.claim(
            &[JobKind::process_capture()],
            ts("2026-12-08T09:00:29Z"),
            jiff::SignedDuration::from_mins(5),
        )
        .await
        .unwrap()
        .is_none(),
        "the job is not due before its run_at"
    );
    let job = s
        .claim(
            &[JobKind::process_capture()],
            run_at,
            jiff::SignedDuration::from_mins(5),
        )
        .await
        .unwrap()
        .expect("the capture's job is claimable at run_at");
    assert_eq!(job.unique_key.as_deref(), Some(key.as_str()));
    let payload: CapturePayload = serde_json::from_value(job.payload).unwrap();
    assert_eq!(payload.capture, saved.id);
    assert_eq!(
        payload.source,
        Some(source),
        "the source message rides in the payload"
    );
    assert_eq!(job.max_attempts, 3);
}

/// A failing job insert saves nothing: `max_attempts: 0` breaks the `jobs`
/// table's `CHECK (max_attempts > 0)` — in Postgres the job goes in last, so the
/// error rolls the whole write back; the memory store refuses 0 before it writes
/// anything. Either way: an error, no capture, no note, no job.
pub async fn a_failing_job_insert_saves_nothing(s: &impl FullStore) {
    use letopis_core::error::StoreError;
    use letopis_core::job::JobKind;
    use letopis_core::ports::CaptureJob;

    let turns = serde_json::json!({"turns": [letopis_core::ids::TurnId::new()]});
    let err = s
        .save_capture_queued(
            text_capture("remember the matcha", ts("2026-12-08T09:00:00Z")),
            ts("2026-12-08T09:00:01Z"),
            CaptureJob {
                source: None,
                source_turns: Some(turns),
                run_at: ts("2026-12-08T09:00:01Z"),
                max_attempts: 0,
            },
        )
        .await
        .expect_err("the job insert fails");
    assert!(
        matches!(err, StoreError::Backend(_)),
        "the refusal is a backend error: {err:?}"
    );
    assert!(
        s.recent_captures(ts("2026-12-01T00:00:00Z"), 10)
            .await
            .unwrap()
            .is_empty(),
        "no capture was saved"
    );
    assert!(
        s.kv_keys("api:session-turns:").await.unwrap().is_empty(),
        "no note was left behind"
    );
    assert!(
        s.claim(
            &[JobKind::process_capture()],
            ts("2026-12-08T09:00:01Z"),
            jiff::SignedDuration::from_mins(5),
        )
        .await
        .unwrap()
        .is_none(),
        "no job was queued"
    );
}

mod counts;
mod image_note;
mod imported;
mod left_behind;
mod status_neutral;

pub use counts::{
    count_captures_since_counts_by_said_at_inclusive,
    count_unprocessed_captures_matches_the_unprocessed_list,
};
pub use image_note::add_image_note_appends_replaces_and_keeps_the_status;
pub use imported::imported_captures_returns_only_the_prefix;
pub use left_behind::unprocessed_captures_are_found_by_state;
pub use status_neutral::set_enrichment_keeps_status_error_and_processed_at;
