//! Contract: the image-note append (`CaptureRepo::add_image_note`).

use super::FullStore;
use crate::fixtures::{text_capture, ts};
use letopis_core::capture::{CaptureStatus, Enrichment, ImageNote};
use letopis_core::error::StoreError;

/// `add_image_note` appends a note, replaces one with the same `sha256` and leaves
/// status, error and `processed_at` alone; an unknown id is `NotFound`. Three
/// captures: three notes with the first replaced (the kept ones keep their order,
/// so `ORDER BY n DESC` fails); a capture with no notes at all, where the first
/// note lands on the empty array (the `COALESCE` fallback — `jsonb_agg` of no rows
/// is NULL) and the second is appended; and a capture with a single note, replaced
/// by the new one. The main capture is `Filed` with an error and a `processed_at`
/// of its own — times and texts that differ from every other value in the test — so
/// the note cannot be mistaken for a status change.
pub async fn add_image_note_appends_replaces_and_keeps_the_status(s: &impl FullStore) {
    let saved = s
        .save_capture(
            text_capture("look at the box", ts("2026-12-08T09:00:00Z")),
            ts("2026-12-08T09:00:01Z"),
        )
        .await
        .unwrap();
    let first = ImageNote {
        sha256: "a".repeat(64),
        description: "a red box".into(),
    };
    let second = ImageNote {
        sha256: "b".repeat(64),
        description: "a green box".into(),
    };
    let third = ImageNote {
        sha256: "c".repeat(64),
        description: "a blue box".into(),
    };
    let replacement = ImageNote {
        sha256: "a".repeat(64),
        description: "a reddest box".into(),
    };
    s.set_enrichment(
        saved.id,
        &Enrichment {
            images: vec![first.clone(), second.clone(), third.clone()],
            ..Enrichment::default()
        },
    )
    .await
    .unwrap();
    s.set_capture_status(
        saved.id,
        CaptureStatus::Filed,
        Some("filed with a note".into()),
        ts("2026-12-08T09:02:00Z"),
    )
    .await
    .unwrap();
    let before = s.capture(saved.id).await.unwrap().expect("saved capture");
    assert_eq!(before.status, CaptureStatus::Filed);
    assert_eq!(
        before.processed_at,
        Some(ts("2026-12-08T09:02:00Z")),
        "the filed capture carries its own processed_at"
    );

    s.add_image_note(saved.id, &replacement).await.unwrap();
    let got = s.capture(saved.id).await.unwrap().expect("saved capture");
    assert_eq!(
        got.enrichment.images,
        vec![second.clone(), third.clone(), replacement],
        "the same sha256 is replaced by the appended note; the others keep their order"
    );
    assert_eq!(got.status, CaptureStatus::Filed, "the status stays");
    assert_eq!(
        got.error.as_deref(),
        Some("filed with a note"),
        "the error stays"
    );
    assert_eq!(got.processed_at, before.processed_at, "processed_at stays");

    // A capture with no notes at all: the first note lands on the empty array —
    // the COALESCE fallback, because `jsonb_agg` of no rows is NULL — then the
    // second is appended. The status stays as it was saved.
    let bare = s
        .save_capture(
            text_capture("another look", ts("2026-12-08T09:00:30Z")),
            ts("2026-12-08T09:00:31Z"),
        )
        .await
        .unwrap();
    s.add_image_note(bare.id, &first).await.unwrap();
    let got = s.capture(bare.id).await.unwrap().expect("saved capture");
    assert_eq!(
        got.enrichment.images,
        vec![first.clone()],
        "the first note lands on the empty array"
    );
    s.add_image_note(bare.id, &second).await.unwrap();
    let got = s.capture(bare.id).await.unwrap().expect("saved capture");
    assert_eq!(
        got.enrichment.images,
        vec![first, second],
        "then the second is appended"
    );
    assert_eq!(
        got.status,
        CaptureStatus::Pending,
        "the bare capture keeps its status"
    );

    // A capture with only one note: replacing it leaves just the new one.
    let single = s
        .save_capture(
            text_capture("one note", ts("2026-12-08T09:01:00Z")),
            ts("2026-12-08T09:01:01Z"),
        )
        .await
        .unwrap();
    let single_replaced = ImageNote {
        sha256: "c".repeat(64),
        description: "a bluest box".into(),
    };
    s.set_enrichment(
        single.id,
        &Enrichment {
            images: vec![third],
            ..Enrichment::default()
        },
    )
    .await
    .unwrap();
    s.add_image_note(single.id, &single_replaced).await.unwrap();
    let got = s.capture(single.id).await.unwrap().expect("saved capture");
    assert_eq!(
        got.enrichment.images,
        vec![single_replaced.clone()],
        "the only note is replaced by the new one"
    );

    let err = s
        .add_image_note(letopis_core::CaptureId::new(), &single_replaced)
        .await
        .expect_err("an unknown capture is not found");
    assert!(
        matches!(err, StoreError::NotFound(_)),
        "unknown id is NotFound: {err:?}"
    );
}
