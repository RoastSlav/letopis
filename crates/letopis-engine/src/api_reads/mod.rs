//! What the HTTP API reads from the knowledge: the per-turn recall block, search, one item,
//! standing pages, what is coming up and the user's profile. The logic lives here so the
//! API crate stays HTTP: it only parses requests and shapes JSON.

mod agenda;
mod captures;
mod history;
mod items;
mod pages;
mod profile;
mod recall;

use std::collections::BTreeMap;

use letopis_core::ids::ItemId;
use letopis_core::item::{Item, Sensitivity};
use letopis_core::passive::PassiveRecord;

use crate::deps::Deps;
use crate::error::EngineError;

pub use agenda::{
    Agenda, AgendaEntry, DAYS_RANGE, DEFAULT_DAYS, MAX_OVERDUE, MAX_UPCOMING, upcoming,
};
pub use captures::{CaptureView, capture};
pub use history::{HistoryRecord, HistoryRequest, history, history_line};
pub use items::{ItemDetail, MAX_SEARCH_LIMIT, item, search};
pub use pages::{PageBlockView, PageDetail, PageSectionView, PageSummary, page, page_list};
pub use profile::{MAX_PROFILE_BLOCKS, MAX_PROFILE_CHARS, Profile, profile};
pub use recall::{
    DEFAULT_MAX_CHARS, DEFAULT_RECALL_LIMIT, MAX_CHARS_RANGE, NO_EMBEDDINGS_NOTE, QUERY_CHARS,
    RECALL_LIMIT_RANGE, RecallBlock, RecallRequest, RecalledItem, recall,
};

/// Whether a client may see this item: an untrusted client never sees a `Sensitive` one.
fn visible(item: &Item, trusted: bool) -> bool {
    trusted || item.sensitivity != Sensitivity::Sensitive
}

/// Whether a client may see this passive record: an untrusted client never sees a
/// `Sensitive` one — and records are `Sensitive` by default.
fn visible_record(record: &PassiveRecord, trusted: bool) -> bool {
    trusted || record.sensitivity != Sensitivity::Sensitive
}

/// The titles of the items' projects that this client may see: an untrusted client never
/// gets a `Sensitive` project's title, so `item_line` shows no project for it.
async fn visible_projects(
    deps: &Deps,
    items: &[Item],
    trusted: bool,
) -> Result<BTreeMap<ItemId, String>, EngineError> {
    let projects = crate::context::numbered::projects_of(deps, items).await?;
    Ok(projects
        .into_iter()
        .filter(|project| visible(project, trusted))
        .map(|project| (project.id, project.title))
        .collect())
}

/// Writes any `</letopis-` in stored text as `<\/letopis-`, so an item cannot close the
/// block from the inside.
fn fence_safe(line: &str) -> String {
    line.replace("</letopis-", "<\\/letopis-")
}
