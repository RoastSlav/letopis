//! Contract: the import's rerun capture read — only the `imported_from` prefix match,
//! newest said first, id breaking ties. Re-exported by [`super`], the generated tests
//! call it as `captures::<name>`.

use crate::contract::FullStore;
use crate::fixtures::{text_capture, ts};
use letopis_core::capture::NewCapture;
use letopis_core::ids::CaptureId;

/// One capture with `imported_from` set, said and saved at `at`.
async fn save_with_from(s: &impl FullStore, from: &str, at: &str) -> CaptureId {
    let mut input: NewCapture = text_capture(&format!("from {from}"), ts(at));
    input.imported_from = Some(from.to_string());
    s.save_capture(input, ts(at)).await.unwrap().id
}

/// `imported_captures` returns the id and `imported_from` of every capture whose
/// `imported_from` starts with `prefix` — only that prefix, `%` and `_` plain text, not
/// patterns — newest said first, the id breaking ties.
pub async fn imported_captures_returns_only_the_prefix(s: &impl FullStore) {
    // Three with the prefix, said 2026-12-01, 2026-12-08 09:00 and 10:00; one without
    // it and one with none at all.
    let old = save_with_from(s, "spike:12", "2026-12-01T10:00:00Z").await;
    let mid = save_with_from(s, "spike:13", "2026-12-08T09:00:00Z").await;
    let marker = save_with_from(s, "spike:marker", "2026-12-08T10:00:00Z").await;
    save_with_from(s, "discord:1", "2026-12-08T11:00:00Z").await;
    let plain = text_capture("no marker", ts("2026-12-08T12:00:00Z"));
    s.save_capture(plain, ts("2026-12-08T12:00:00Z"))
        .await
        .unwrap();

    let got = s.imported_captures("spike:").await.unwrap();
    let ids: Vec<CaptureId> = got.iter().map(|(id, _)| *id).collect();
    assert_eq!(
        ids,
        vec![marker, mid, old],
        "newest said first, only the prefix"
    );
    assert_eq!(got[0].1, "spike:marker", "the marker rides with the prefix");

    // The id breaks a tie: the same said time comes back newest id first.
    let at = "2026-12-09T10:00:00Z";
    let first = save_with_from(s, "spike:21", at).await;
    let second = save_with_from(s, "spike:22", at).await;
    let tied = s.imported_captures("spike:2").await.unwrap();
    let tied_ids: Vec<CaptureId> = tied.iter().map(|(id, _)| *id).collect();
    let mut expected = vec![first, second];
    expected.sort_unstable();
    expected.reverse();
    assert_eq!(tied_ids, expected, "the id breaks the tie");

    // `%` is plain text: the prefix "spike:%" matches only the literal one, never the
    // wildcard-shaped one a LIKE compare would take.
    let literal = save_with_from(s, "spike:%x", "2026-12-10T10:00:00Z").await;
    save_with_from(s, "spike:1x", "2026-12-10T09:00:00Z").await;
    let pct = s.imported_captures("spike:%").await.unwrap();
    let pct_ids: Vec<CaptureId> = pct.iter().map(|(id, _)| *id).collect();
    assert_eq!(
        pct_ids,
        vec![literal],
        "% is plain text, not a pattern: {pct_ids:?}"
    );
}
