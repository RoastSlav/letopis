//! Contract: `set_enrichment` is status-neutral — it stores the enrichment
//! and touches nothing else.

use super::FullStore;
use crate::fixtures::{text_capture, ts};
use letopis_core::capture::{CaptureStatus, Enrichment, ImageNote};
use letopis_core::error::FetchError;
use letopis_core::web_page::LinkPage;

/// `set_enrichment` keeps status, error and `processed_at`: a `Filed`, a `Checked`
/// and a `Failed` capture (with an error) each keep their own status, time and error
/// when enrichment is stored over them, and the enrichment is stored whole. Three
/// captures, three statuses, three times — every value differs from the others, so a
/// capture cannot inherit another's status or time.
pub async fn set_enrichment_keeps_status_error_and_processed_at(s: &impl FullStore) {
    let enrichment = Enrichment {
        transcript: Some("heard this".into()),
        pages: vec![LinkPage::Failed {
            url: "https://c.example".into(),
            error: FetchError::Blocked { status: 429 },
        }],
        images: vec![ImageNote {
            sha256: "ef".repeat(32),
            description: "a shelf".into(),
        }],
        documents: Vec::new(),
    };
    for (index, (status, error, at)) in [
        (CaptureStatus::Filed, None, "2026-12-08T09:02:00Z"),
        (CaptureStatus::Checked, None, "2026-12-08T09:03:00Z"),
        (
            CaptureStatus::Failed,
            Some("model down".to_string()),
            "2026-12-08T09:04:00Z",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let saved = s
            .save_capture(
                text_capture(&format!("capture {index}"), ts("2026-12-08T09:00:00Z")),
                ts("2026-12-08T09:00:01Z"),
            )
            .await
            .unwrap();
        s.set_capture_status(saved.id, status, error.clone(), ts(at))
            .await
            .unwrap();
        s.set_enrichment(saved.id, &enrichment).await.unwrap();
        let got = s.capture(saved.id).await.unwrap().expect("saved capture");
        assert_eq!(got.status, status, "the status stays");
        assert_eq!(got.error, error, "the error stays");
        assert_eq!(
            got.processed_at,
            Some(ts(at)),
            "the processed_at of the status write stays"
        );
        assert_eq!(got.enrichment, enrichment, "the enrichment is stored whole");
    }
}
