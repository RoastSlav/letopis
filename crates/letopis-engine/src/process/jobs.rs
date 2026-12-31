//! Queuing the follow-up jobs the process step creates: the check step and the
//! embed job. A failure is logged, not fatal — the capture is filed either way.

use crate::deps::Deps;
use jiff::Timestamp;
use letopis_core::ids::{CaptureId, RunId};
use letopis_core::job::{JobKind, NewJob};

use super::{CheckPayload, ReceiptNote};

/// How many attempts a `check_capture` job gets before the queue gives up.
const CHECK_ATTEMPTS: u32 = 3;
/// How many attempts an `embed` job gets before the queue gives up.
const EMBED_ATTEMPTS: u32 = 3;

/// Enqueues the check step for the run, so the user never waits for it. `receipt` is
/// the receipt message the check folds its fixes into; `None` when
/// nothing was sent (a CLI capture).
pub async fn enqueue_check(
    deps: &Deps,
    capture: CaptureId,
    run: RunId,
    receipt: Option<ReceiptNote>,
    now: Timestamp,
) {
    let payload = match serde_json::to_value(CheckPayload {
        capture,
        run,
        receipt,
    }) {
        Ok(payload) => payload,
        Err(e) => {
            tracing::error!(error = %e, "the check payload did not serialize");
            return;
        }
    };
    if let Err(e) = deps
        .store
        .enqueue(NewJob {
            kind: JobKind::check_capture(),
            payload,
            run_at: now,
            unique_key: Some(format!("check:{capture}")),
            max_attempts: CHECK_ATTEMPTS,
        })
        .await
    {
        tracing::error!(error = %e, "could not enqueue check_capture");
    }
}

/// Enqueues the embed job, so vectors for new and stale items are computed soon.
/// The unique key keeps one pending at a time: a second enqueue while one exists is
/// dropped by the queue. A failure is logged, not fatal — embeddings are a nicety.
pub async fn enqueue_embed(deps: &Deps, now: Timestamp) {
    if let Err(e) = deps
        .store
        .enqueue(NewJob {
            kind: JobKind::embed(),
            payload: serde_json::json!({}),
            run_at: now,
            unique_key: Some("embed".to_string()),
            max_attempts: EMBED_ATTEMPTS,
        })
        .await
    {
        tracing::error!(error = %e, "could not enqueue embed");
    }
}
