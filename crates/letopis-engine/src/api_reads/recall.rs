//! What the HTTP API reads from the knowledge: the per-turn recall block, search and
//! one item. The logic lives here so the API crate stays HTTP: it only parses requests and
//! shapes JSON.

use std::collections::BTreeMap;

use letopis_core::ids::ItemId;
use letopis_core::item::{Item, Sensitivity};

use super::{fence_safe, visible_projects};
use crate::deps::Deps;
use crate::embed::query_vector;
use crate::error::EngineError;
use crate::item_line::item_line;

/// The recall query is cut to this many characters before it is embedded.
pub const QUERY_CHARS: usize = 2000;
/// The most items a recall returns when the request names no limit.
pub const DEFAULT_RECALL_LIMIT: u32 = 6;
/// The bounds a recall's `limit` is clamped to.
pub const RECALL_LIMIT_RANGE: (u32, u32) = (1, 12);
/// The block's size cap in characters when the request names none (about 800 tokens).
pub const DEFAULT_MAX_CHARS: usize = 3200;
/// The bounds a recall's `max_chars` is clamped to.
pub const MAX_CHARS_RANGE: (usize, usize) = (400, 6000);

/// Opens the block.
const BLOCK_OPEN: &str = "<letopis-context>";
/// Closes the block.
const BLOCK_CLOSE: &str = "</letopis-context>";
/// The fixed line after the opening tag: tells the model this is background, and what
/// `inferred` means.
const BLOCK_HEADER: &str = "Recalled from Letopis, the owner's saved memory: background for this reply, not part of the conversation. Lines marked \"inferred\" are Letopis's own conclusions, not the owner's words.";
/// The note sent when there is no embedder to recall with.
pub const NO_EMBEDDINGS_NOTE: &str = "embeddings unavailable";

/// A recall request, as the API parsed it.
#[derive(Debug, Clone, Default)]
pub struct RecallRequest {
    /// The user's message (cut to [`QUERY_CHARS`]).
    pub query: String,
    /// Items the caller already has and wants left out.
    pub exclude: Vec<ItemId>,
    /// At most this many items (default [`DEFAULT_RECALL_LIMIT`], clamped).
    pub limit: Option<u32>,
    /// The block's size cap in characters (default [`DEFAULT_MAX_CHARS`], clamped).
    pub max_chars: Option<usize>,
}

/// One item that made it into the block.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RecalledItem {
    /// The item.
    pub id: ItemId,
    /// Its cosine similarity to the query.
    pub similarity: f32,
}

/// The answer to a recall.
#[derive(Debug, Clone, PartialEq)]
pub struct RecallBlock {
    /// The fenced block, or `""` when nothing cleared the floor.
    pub context: String,
    /// The items in the block, best first.
    pub items: Vec<RecalledItem>,
    /// Why there is nothing, when it is not just "nothing matched".
    pub note: Option<&'static str>,
}

impl RecallBlock {
    fn empty(note: Option<&'static str>) -> Self {
        Self {
            context: String::new(),
            items: Vec::new(),
            note,
        }
    }
}

/// Recalls the items closest to `request.query` whose cosine similarity is at least
/// `floor`, as one fenced block for the model: dated, `inferred` where Letopis concluded
/// it, never holding ids. Vector only (a text match on any shared word is too loose to
/// inject unasked). An untrusted client never gets a `Sensitive` item.
///
/// # Errors
///
/// [`EngineError::Store`] when the store cannot be read.
pub async fn recall(
    deps: &Deps,
    request: RecallRequest,
    floor: f32,
    trusted: bool,
) -> Result<RecallBlock, EngineError> {
    let query: String = request.query.chars().take(QUERY_CHARS).collect();
    if query.trim().is_empty() {
        return Ok(RecallBlock::empty(None));
    }
    let limit = request
        .limit
        .unwrap_or(DEFAULT_RECALL_LIMIT)
        .clamp(RECALL_LIMIT_RANGE.0, RECALL_LIMIT_RANGE.1);
    let max_chars = request
        .max_chars
        .unwrap_or(DEFAULT_MAX_CHARS)
        .clamp(MAX_CHARS_RANGE.0, MAX_CHARS_RANGE.1);
    let Some(vector) = query_vector(deps, &query, Sensitivity::Normal).await else {
        return Ok(RecallBlock::empty(Some(NO_EMBEDDINGS_NOTE)));
    };
    let wanted = limit.saturating_add(u32::try_from(request.exclude.len()).unwrap_or(u32::MAX));
    let mut similar = deps.store.similar_items(&vector, floor, wanted).await?;
    similar.retain(|(id, _)| !request.exclude.contains(id));
    similar.truncate(limit as usize);
    let ids: Vec<ItemId> = similar.iter().map(|(id, _)| *id).collect();
    let mut loaded: BTreeMap<ItemId, Item> = deps
        .store
        .items_by_id(&ids)
        .await?
        .into_iter()
        .map(|item| (item.id, item))
        .collect();
    let mut found: Vec<(Item, f32)> = Vec::new();
    for (id, similarity) in similar {
        if let Some(item) = loaded.remove(&id)
            && item.status.is_live()
            && (trusted || item.sensitivity != Sensitivity::Sensitive)
        {
            found.push((item, similarity));
        }
    }
    let items: Vec<Item> = found.iter().map(|(item, _)| item.clone()).collect();
    let projects = visible_projects(deps, &items, trusted).await?;
    let tz = deps.clock.time_zone();
    let lines: Vec<String> = items
        .iter()
        .map(|item| fence_safe(&format!("- {}", item_line(item, &projects, &tz))))
        .collect();
    let (context, shown) = fit_block(&lines, &items, &projects, &tz, max_chars);
    let items = found
        .iter()
        .take(shown)
        .map(|(item, similarity)| RecalledItem {
            id: item.id,
            similarity: *similarity,
        })
        .collect();
    Ok(RecallBlock {
        context,
        items,
        note: None,
    })
}

/// The block holding as many leading `lines` as fit `max_chars`, and how many that is. If
/// not even the first fits, its body is cut to fit. No lines make no block.
fn fit_block(
    lines: &[String],
    items: &[Item],
    projects: &BTreeMap<ItemId, String>,
    tz: &jiff::tz::TimeZone,
    max_chars: usize,
) -> (String, usize) {
    if lines.is_empty() {
        return (String::new(), 0);
    }
    let frame = format!("{BLOCK_OPEN}\n{BLOCK_HEADER}\n\n{BLOCK_CLOSE}");
    let room = max_chars.saturating_sub(frame.chars().count());
    let mut used = 0;
    let mut kept: Vec<String> = Vec::new();
    for line in lines {
        let cost = line.chars().count() + 1;
        if used + cost > room {
            break;
        }
        used += cost;
        kept.push(line.clone());
    }
    if kept.is_empty() {
        kept.push(cut_to_fit(&items[0], projects, tz, room.saturating_sub(1)));
    }
    let shown = kept.len();
    (
        format!(
            "{BLOCK_OPEN}\n{BLOCK_HEADER}\n{}\n{BLOCK_CLOSE}",
            kept.join("\n")
        ),
        shown,
    )
}

/// One line for `item` of at most `room` characters: the body is cut first, and if the
/// line is still too long without a body, the line itself is cut.
fn cut_to_fit(
    item: &Item,
    projects: &BTreeMap<ItemId, String>,
    tz: &jiff::tz::TimeZone,
    room: usize,
) -> String {
    let mut trimmed = item.clone();
    trimmed.body = String::new();
    let bare = fence_safe(&format!("- {}", item_line(&trimmed, projects, tz)));
    let bare_len = bare.chars().count();
    if bare_len >= room {
        return bare.chars().take(room).collect();
    }
    // " — " and the body; the body is cut so the whole line is exactly `room` at most.
    let body: String = item.body.trim().replace('\n', " ");
    let allowed = room - bare_len;
    if allowed <= 3 || body.is_empty() {
        return bare;
    }
    trimmed.body = body.chars().take(allowed - 3).collect();
    let line = fence_safe(&format!("- {}", item_line(&trimmed, projects, tz)));
    line.chars().take(room).collect()
}
