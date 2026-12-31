//! Assembling what the answer step shows the model: the question, the recent
//! conversation, the related items and the items of the people and projects the question
//! names, the images that can be shown, the preferences and the tools. The model refers
//! to items only by their numbers and to images only by their numbers (rule R12).

use crate::context::NumberedItem;
use crate::context::{arrival, now_line};
use crate::deps::Deps;
use crate::error::EngineError;
use crate::tools::Tools;
use jiff::Timestamp;
use letopis_core::capture::Capture;
use letopis_core::change::RunKind;
use letopis_core::item::{Item, Sensitivity};
use letopis_core::turn::Speaker;

use super::about;
use super::collect::{Collected, collect_ids};
use super::images::{ShownImage, showable_images};
use super::pages;
use super::render::{raw_message, render_line};
use crate::context::numbered::project_titles;

/// Characters per token, the rough estimate the budget fills by (~3: Cyrillic text runs
/// at about three characters per token, so the estimate errs toward showing fewer items
/// rather than more). The budget covers the items only — the turns, the preferences and
/// the tools sit outside it. No tokenizer dependency; the estimate is
/// conservative on both sides by construction.
const CHARS_PER_TOKEN: usize = 3;

/// What the answer step assembles for one question.
#[derive(Debug, Clone, PartialEq)]
pub struct AnswerContext {
    /// Now in the user's zone, like "Wednesday 2026-12-09 10:00 (Europe/Sofia)".
    pub now_local: String,
    /// How the question arrived, like "a voice message on Discord".
    pub arrival: String,
    /// The question itself — the user's raw message, primary.
    pub question: String,
    /// The quick pass's expanded question, when it differs from the raw message: shown
    /// to the model as a labelled addition, never as the question itself.
    pub expansion: Option<String>,
    /// The recent conversation of the same channel, "user: …" / "bayun: …", oldest first.
    pub recent: Vec<String>,
    /// The numbered knowledge items, numbered from 1 by their position.
    pub items: Vec<NumberedItem>,
    /// The structural pages' blocks, at the top: the pages of the people and
    /// projects the context shows, by id — never a word match.
    pub page_blocks: Vec<String>,
    /// The PAGES index: the live pages the structural pass did not show,
    /// numbered from 1; the model reads one with `read_page`.
    pub pages: Vec<pages::NumberedPage>,
    /// The images that can be shown, numbered from 1 by their position.
    pub images: Vec<ShownImage>,
    /// The active preference texts, oldest first.
    pub preferences: Vec<String>,
    /// The registered tools, one line each.
    pub tools: String,
    /// The strictest sensitivity of the capture and everything shown: the request
    /// goes to the model at this level, never above it.
    pub sensitivity: Sensitivity,
    /// Whether this message was filed as something (a capture filing run produced
    /// changes). The reply prompt uses this to never claim "noted/saved/recorded" when
    /// nothing was filed.
    pub filed_this_message: bool,
    /// When the old history was imported, like "2026-12-02 16:45" in the clock's zone,
    /// `(none)` when there was no import — the date "since the import" questions use.
    pub last_import: Option<String>,
}

impl AnswerContext {
    /// The values that fill the prompt template, with "(none)" for empty sections.
    pub fn prompt_values(&self) -> Vec<(&'static str, String)> {
        vec![
            ("now_local", self.now_local.clone()),
            (
                "last_import",
                self.last_import.clone().unwrap_or("(none)".to_string()),
            ),
            ("arrival", self.arrival.clone()),
            ("question", self.question.clone()),
            ("expansion", self.expansion_section()),
            ("recent", crate::prompt::section(&self.recent)),
            ("page_blocks", crate::prompt::section(&self.page_blocks)),
            ("pages", crate::prompt::section(&self.page_index_lines())),
            ("items", crate::prompt::section(&self.item_lines())),
            ("images", crate::prompt::section(&self.image_lines())),
            ("preferences", crate::prompt::section(&self.preferences)),
            (
                "tools",
                if self.tools.is_empty() {
                    "(none)".to_string()
                } else {
                    self.tools.clone()
                },
            ),
            (
                "filed_this_message",
                if self.filed_this_message {
                    "yes — this message was filed (a change was recorded)".to_string()
                } else {
                    "no — nothing from this message was filed as an item or update".to_string()
                },
            ),
        ]
    }

    /// The numbered lines as shown, numbers included (the model needs them).
    fn item_lines(&self) -> Vec<String> {
        self.items.iter().map(|item| item.line.clone()).collect()
    }

    /// The PAGES index as shown: "1. Who is Mira to me?".
    fn page_index_lines(&self) -> Vec<String> {
        self.pages
            .iter()
            .enumerate()
            .map(|(index, page)| format!("{}. {}", index + 1, page.question))
            .collect()
    }

    /// The labelled expansion section: empty when the quick pass's
    /// question is the raw message itself, otherwise the expansion under its label —
    /// an addition to the question, never a replacement of it. Capped at 2000
    /// characters, char-safe (rule R13).
    fn expansion_section(&self) -> String {
        let Some(expansion) = &self.expansion else {
            return String::new();
        };
        let expansion = expansion.trim();
        if expansion.is_empty() {
            return String::new();
        }
        let cut: String = expansion.chars().take(2000).collect();
        format!(
            "\n\nTHE MESSAGE, READ WITH THE CONVERSATION (the filing step's reading of \
             it — an addition to the question, not a replacement):\n{cut}"
        )
    }

    /// The images as shown: "1. what it shows".
    fn image_lines(&self) -> Vec<String> {
        self.images
            .iter()
            .enumerate()
            .map(|(index, image)| format!("{}. {}", index + 1, image.description))
            .collect()
    }
}

/// Assembles the context for answering `question` asked in `capture`: the recent
/// turns, the related items, the items of the people and projects the question names,
/// the image notes of the captures behind those items, the preferences and the tools.
/// The items fill the context by size: they go in rank order until `budget` tokens are
/// used. The items the current capture filed are always in, even past the budget. The
/// budget covers the items only: the turns, the preferences and the tools sit outside it.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub async fn assemble(
    deps: &Deps,
    capture: &Capture,
    question: &str,
    tools: &Tools,
    budget: usize,
) -> Result<AnswerContext, EngineError> {
    let now = deps.clock.now();
    let tz = deps.clock.time_zone();
    let zoned = now.to_zoned_datetime(tz.clone());
    let now_local = now_line(&zoned, &tz);
    // The day the question is asked (R14): repeating dates compute from it.
    let today = zoned.date();

    let mut collected = Collected::new(capture.input.sensitivity);
    let (recent, turns_sensitivity) = recent_turns(deps, capture, now).await?;
    collect_ids(deps, capture, question, today, &mut collected).await?;
    let items = deps.store.items_by_id(&collected.ids).await?;
    // Source documents for items: excerpts the model can read.
    let mut source_capture_ids: Vec<letopis_core::ids::CaptureId> = Vec::new();
    for item in &items {
        source_capture_ids.extend(item.captures.iter().copied());
    }
    let source_by_id: std::collections::BTreeMap<letopis_core::ids::CaptureId, Capture> =
        if source_capture_ids.is_empty() {
            std::collections::BTreeMap::new()
        } else {
            deps.store
                .captures_by_ids(&source_capture_ids)
                .await?
                .into_iter()
                .map(|source| (source.id, source))
                .collect()
        };
    // Which captures an item may bring is decided per item in `document_excerpt`
    // (fix): one item's right never carries another's, so a found
    // item sharing a capture with a riding-only one cannot put the riding-only
    // one's line over the level. The request's level still comes from
    // `showable_images` over the shown items with the same rule.
    // The pages of the people and projects the context holds ride along at the
    // top (structurally, by id — never a word match); they count toward the token
    // budget, so the items fill what is left. The index filter sees the
    // request's own sensitivity: a Normal request never shows a
    // Sensitive page's question.
    let pages = pages::pass(deps, &items, capture.input.sensitivity).await?;
    // The index counts too: its lines go into the prompt as
    // "N. question", and the budget covers them like the structural blocks.
    let page_chars: usize = pages
        .structural
        .iter()
        .map(|block| block.chars().count())
        .sum::<usize>()
        + pages
            .index
            .iter()
            .enumerate()
            .map(|(number, page)| format!("{}. {}", number + 1, page.question).chars().count())
            .sum::<usize>();
    let budget = budget.saturating_sub(page_chars / CHARS_PER_TOKEN);
    let project_titles = project_titles(deps, &items).await?;
    // Fill by size: rank order until the budget is full; the always-in
    // items (the ones the current capture filed) come first and are never cut. The most
    // relevant item is always shown, even past the budget — an empty context answers
    // nothing. Each body is capped to a quarter of the budget in characters,
    // so one long item cannot fill everything.
    let body_cap = budget * CHARS_PER_TOKEN / 4;
    let mut numbered: Vec<NumberedItem> = Vec::new();
    let mut shown: Vec<Item> = Vec::new();
    let mut used = 0usize;
    let mut seen_docs: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut doc_total: usize = 0;
    for (index, item) in items.iter().enumerate() {
        let mut line = render_line(index + 1, item, &project_titles, body_cap, &zoned, &tz);
        if let Some(excerpt) = super::render::document_excerpt(
            item,
            &source_by_id,
            &collected.found,
            capture.input.sensitivity,
            &mut seen_docs,
            &mut doc_total,
        ) {
            line.push(' ');
            line.push_str(&excerpt);
        }
        let cost = line.chars().count() / CHARS_PER_TOKEN;
        if index >= collected.always && !numbered.is_empty() && used + cost > budget {
            break;
        }
        used += cost;
        shown.push(item.clone());
        numbered.push(NumberedItem {
            id: item.id,
            kind: item.kind,
            title: item.title.clone(),
            line,
        });
    }
    // Sensitivity and images from the shown items only: an item cut by
    // the budget never reaches the model, so it must not raise the request to
    // `Sensitive` — on a cloud-only deployment that would fail the answer — nor carry
    // its images. An item that only rides in the context brings only pictures whose
    // capture is not stricter than the question's own capture.
    let mut sensitivity = capture.input.sensitivity.stricter(turns_sensitivity);
    for item in &shown {
        sensitivity = sensitivity.stricter(item.sensitivity);
    }
    // The structural pages' sensitivity joins: they are shown, so what
    // they were built from decides how strict the request is.
    sensitivity = sensitivity.stricter(pages.sensitivity);
    let (images, capture_sensitivity) =
        showable_images(deps, &shown, &collected.found, capture.input.sensitivity).await?;
    sensitivity = sensitivity.stricter(capture_sensitivity);
    let preferences = deps
        .store
        .active_preferences()
        .await?
        .into_iter()
        .map(|pref| pref.text)
        .collect();
    let filed_this_message = filed_something(deps, capture).await;
    let last_import = last_import_at(deps).await?;

    Ok(AnswerContext {
        now_local,
        arrival: arrival(capture),
        // The user's raw message is the question; the quick pass's
        // expanded question, when it differs, rides along as a labelled addition.
        question: raw_message(capture),
        expansion: expansion_of(capture, question),
        recent,
        items: numbered,
        page_blocks: pages.structural,
        pages: pages.index,
        images,
        preferences,
        tools: tools.describe_all(),
        sensitivity,
        filed_this_message,
        last_import,
    })
}

/// The quick pass's expanded question when it differs from the raw message:
/// `None` when they are the same text or the expansion is empty, so the
/// prompt shows the expansion only as an addition.
fn expansion_of(capture: &Capture, question: &str) -> Option<String> {
    let question = question.trim();
    if question.is_empty() || question == raw_message(capture).trim() {
        None
    } else {
        Some(question.to_string())
    }
}

/// Whether a filing run recorded any change for this capture: the reply
/// prompt uses it to avoid claiming something was saved when nothing was.
async fn filed_something(deps: &Deps, capture: &Capture) -> bool {
    match deps.store.recent_runs(Some(RunKind::Filing), 50).await {
        Ok(runs) => runs
            .iter()
            .any(|r| r.capture == Some(capture.id) && !r.undone && r.changes > 0),
        Err(e) => {
            tracing::warn!(
                error = %e,
                capture = %capture.id,
                "could not read runs for filed-this-message"
            );
            // Safer than claiming it was saved.
            false
        }
    }
}

/// When the old history was imported: the newest `Import` run that is not
/// undone and changed something, formatted "2026-12-02 16:45" in the clock's zone, or
/// `None` when there was no such run. An undone import does not count, and neither do
/// collector uploads — those are passive records, not runs. A failed read propagates,
/// like the other reads of `assemble`.
async fn last_import_at(deps: &Deps) -> Result<Option<String>, EngineError> {
    let runs = deps.store.recent_runs(Some(RunKind::Import), 200).await?;
    let tz = deps.clock.time_zone();
    Ok(runs
        .iter()
        .find(|run| !run.undone && run.changes > 0)
        .map(|run| {
            run.at
                .to_zoned_datetime(tz.clone())
                .strftime("%Y-%m-%d %H:%M")
                .to_string()
        }))
}

/// The recent turns of the capture's channel, as "user: …" / "bayun: …", each
/// with its " [about: …]" suffix when the turn recorded what it was about (the
/// suffix is skipped when the read fails), and the strictest sensitivity of the turns
/// shown. The about-records of the Bayun turns are read once, in one batch; a failed
/// read logs a warning and keeps every line plain.
async fn recent_turns(
    deps: &Deps,
    capture: &Capture,
    now: Timestamp,
) -> Result<(Vec<String>, Sensitivity), EngineError> {
    let turns = crate::context::turns::recent_turn_rows(deps, capture, now).await?;
    let keys: Vec<String> = turns
        .iter()
        .filter(|turn| turn.speaker == Speaker::Bayun)
        .map(|turn| about::kv_key(&turn.id))
        .collect();
    let stored: std::collections::HashMap<String, serde_json::Value> =
        match deps.store.kv_get_many(&keys).await {
            Ok(pairs) => pairs.into_iter().collect(),
            Err(e) => {
                tracing::warn!(error = %e, "could not read what the turns were about");
                std::collections::HashMap::new()
            }
        };
    let out = turns
        .iter()
        .map(|turn| about::turn_line(turn, stored.get(&about::kv_key(&turn.id))))
        .collect();
    Ok((out, crate::context::turns::sensitivity_of_turns(&turns)))
}
