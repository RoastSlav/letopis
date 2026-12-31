//! The receipt's buttons: "Add to tests" on a correcting receipt.

use crate::deps::Deps;
use letopis_core::change::AppliedRun;
use letopis_core::chat::{Button, ButtonAction};
use letopis_core::ids::CaptureId;

/// The "Add to tests" button for the filing run `run`, when it corrected an earlier
/// model-made item; `None` when it did not, or when the check fails — a
/// failed check is logged and the receipt goes out without the button. The button
/// carries the capture and the run, so the press can rebuild the case.
pub async fn add_to_tests(deps: &Deps, capture: CaptureId, run: &AppliedRun) -> Option<Button> {
    match crate::golden::corrects_model_item(deps, run).await {
        Ok(true) => Some(Button {
            label: "Add to tests".to_string(),
            action: ButtonAction::AddGolden {
                capture,
                run: run.run,
            },
        }),
        Ok(false) => None,
        Err(e) => {
            tracing::error!(error = %e, "could not check whether the filing corrected a model item");
            None
        }
    }
}
