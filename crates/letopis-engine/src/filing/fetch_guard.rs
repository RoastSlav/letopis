//! The fetch-error guard (a code backstop): a failed fetch
//! (404, 429, blocked) is recorded as the link's status (`LinkPage::Failed` on the
//! capture), never as an item's title, details or price. The quick pass's prompt rule asks
//! the model for this; this module holds the line when the model does not.
//!
//! The signal is structural — the fetch result's own error message, read back from the
//! capture's enrichment — not a list of error phrases.

use letopis_core::capture::Capture;
use letopis_core::change::ChangeOp;
use letopis_core::web_page::LinkPage;

/// Drop any proposed item body or details that carry one of the capture's recorded fetch
/// errors, so a failed fetch never becomes an item's description. Called once over the
/// built change set, before it is validated.
///
/// A `Create`'s body is cleared outright (the item keeps its title and URL — the link's
/// status). An `Update`'s body is cleared only when the patch carries other changes too:
/// an empty patch is not a valid op, and dropping the whole op would renumber the
/// `ItemRef::New` indices that later ops point at, so a body-only update is left alone.
/// Each drop is a warning for the receipt.
pub(super) fn scrub(ops: &mut [ChangeOp], capture: &Capture, warnings: &mut Vec<String>) {
    let errors = recorded_fetch_errors(capture);
    if errors.is_empty() {
        return;
    }
    for op in ops.iter_mut() {
        match op {
            ChangeOp::Create { draft, .. } if carries(&draft.body, &errors) => {
                warnings.push(format!(
                    "dropped \"{}\"'s details: a fetch error, not content",
                    draft.title
                ));
                draft.body.clear();
            }
            ChangeOp::Update { patch, .. }
                if patch.body.as_deref().is_some_and(|b| carries(b, &errors)) =>
            {
                let mut probe = patch.clone();
                probe.body = None;
                if !probe.is_empty() {
                    patch.body = None;
                    warnings
                        .push("dropped updated details: a fetch error, not content".to_string());
                }
            }
            _ => {}
        }
    }
}

/// The messages of the capture's recorded fetch errors — the structural signal the guard
/// matches against: each failed link's `FetchError`, as the fetch result wrote it.
fn recorded_fetch_errors(capture: &Capture) -> Vec<String> {
    capture
        .enrichment
        .pages
        .iter()
        .filter_map(|page| match page {
            LinkPage::Failed { error, .. } => Some(error.to_string()),
            LinkPage::Fetched(_) => None,
        })
        .collect()
}

/// Whether `text` carries one of the recorded fetch errors: the error's own message, as a
/// substring, case-folded. A legitimate description that happens to quote none of them is
/// left untouched.
fn carries(text: &str, errors: &[String]) -> bool {
    let lower = text.to_lowercase();
    errors.iter().any(|error| {
        let error = error.to_lowercase();
        !error.is_empty() && lower.contains(&error)
    })
}
