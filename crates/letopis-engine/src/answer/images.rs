//! The images the answer step can show (rule R12): the image notes of the captures
//! behind the shown items, with the sensitivity each carries.

use crate::deps::Deps;
use crate::error::EngineError;
use crate::tools::ToolCtx;
use letopis_core::capture::Capture;
use letopis_core::ids::{CaptureId, ItemId};
use letopis_core::item::{Item, Sensitivity};
use std::collections::{HashMap, HashSet};

use super::context::AnswerContext;

/// One image that can be shown, with what it shows (rule R12: the model sees the number
/// and the description, never the path or the hash).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShownImage {
    /// The image's SHA-256, what gets attached to the answer.
    pub sha256: String,
    /// What the vision model saw in it.
    pub description: String,
    /// The strictest sensitivity of the captures the image came from.
    pub sensitivity: Sensitivity,
}

/// The images to attach: the ones `show_images` recorded, then the ones in the final
/// answer's "show", mapped through the shown images (rule R12), without repeats. Out of
/// range numbers are dropped.
pub(super) fn chosen_images(
    ctx: &AnswerContext,
    tool_ctx: &ToolCtx,
    show: Vec<usize>,
) -> Vec<String> {
    // A poisoned lock means a panic inside a tool earlier; answering without the picked
    // images is the safe fallback.
    let picked: Vec<usize> = tool_ctx
        .shown
        .lock()
        .map(|shown| shown.clone())
        .unwrap_or_default();
    let mut images: Vec<String> = Vec::new();
    for number in picked.into_iter().chain(show) {
        if let Some(image) = number
            .checked_sub(1)
            .and_then(|index| ctx.images.get(index))
        {
            let sha = image.sha256.clone();
            if !images.contains(&sha) {
                images.push(sha);
            }
        }
    }
    images
}

/// The capture rule for everything an item brings into the answer: an item found for the question (`found` — search, hop, the named people
/// and projects, the items this message filed) brings every capture behind it; an item
/// that only rides in the context brings only captures not stricter than `base` — the
/// question's own capture's sensitivity. A capture that is not brought stays out and
/// raises nothing, whatever it carries (pictures, documents, …).
pub(super) fn brings_capture(
    item: &Item,
    capture: &Capture,
    found: &HashSet<ItemId>,
    base: Sensitivity,
) -> bool {
    found.contains(&item.id) || base.stricter(capture.input.sensitivity) == base
}

/// The images that can be shown: the image notes of the captures behind `items`,
/// without repeats, plus the strictest sensitivity of those captures. Each image carries
/// the strictest sensitivity of the captures it came from, so the tools can raise the
/// answer's sensitivity when one is recorded.
///
/// Which captures an item may bring is [`brings_capture`]: a found item brings every
/// capture behind it (today's rule — its picture comes along and raises the request);
/// a riding-only item brings only captures not stricter than `base`, and a brought
/// capture raises the request to its level even when it carries no picture.
pub(super) async fn showable_images(
    deps: &Deps,
    items: &[Item],
    found: &HashSet<ItemId>,
    base: Sensitivity,
) -> Result<(Vec<ShownImage>, Sensitivity), EngineError> {
    let mut images: Vec<ShownImage> = Vec::new();
    let mut seen_sha: HashMap<String, usize> = HashMap::new();
    let mut seen_capture: HashSet<CaptureId> = HashSet::new();
    let mut sensitivity = Sensitivity::Normal;
    let mut capture_ids: Vec<CaptureId> = items
        .iter()
        .flat_map(|item| item.captures.iter().copied())
        .collect();
    capture_ids.retain(|id| seen_capture.insert(*id));
    // One batched read, in the order asked — the same captures the loop
    // read one at a time, unknown ids skipped by the port.
    for capture in deps.store.captures_by_ids(&capture_ids).await? {
        // A stricter capture behind a riding-only item stays out: the question
        // never found it, so what it carries must not make every answer Sensitive.
        let brings = items.iter().any(|item| {
            item.captures.contains(&capture.id) && brings_capture(item, &capture, found, base)
        });
        if !brings {
            continue;
        }
        sensitivity = sensitivity.stricter(capture.input.sensitivity);
        for note in &capture.enrichment.images {
            match seen_sha.get(&note.sha256) {
                Some(&index) => {
                    images[index].sensitivity = images[index]
                        .sensitivity
                        .stricter(capture.input.sensitivity);
                }
                None => {
                    seen_sha.insert(note.sha256.clone(), images.len());
                    images.push(ShownImage {
                        sha256: note.sha256.clone(),
                        description: note.description.clone(),
                        sensitivity: capture.input.sensitivity,
                    });
                }
            }
        }
    }
    Ok((images, sensitivity))
}
