//! The quick pass verdict helpers: which shown candidates the reply covered, the
//! never-fail fill for the ones it left out, and the stated times the date guard
//! compares against.

use crate::context::FilingContext;
use crate::deps::Deps;
use crate::error::EngineError;
use crate::filing::{self, FilingJson};
use jiff::Timestamp;
use letopis_core::ids::{CaptureId, ItemId};
use letopis_core::item::Item;
use letopis_core::ports::SearchHit;
use std::collections::{BTreeMap, BTreeSet};

/// The numbers (1-based, as the model sees them) of the shown candidates: the numbered
/// items the search hit (every candidate needs a verdict; the open
/// actionable items shown without a hit are not candidates).
pub(super) fn candidate_numbers(hits: &[SearchHit], ctx: &FilingContext) -> Vec<usize> {
    ctx.items
        .iter()
        .enumerate()
        .filter(|(_, item)| hits.iter().any(|hit| hit.item == item.id))
        .map(|(index, _)| index + 1)
        .collect()
}

/// The candidate numbers the reply's verdicts do not cover.
pub(super) fn missing_verdicts(json: &FilingJson, shown: &[usize]) -> Vec<usize> {
    let covered: BTreeSet<usize> = json
        .verdicts
        .iter()
        .flatten()
        .map(|verdict| verdict.item)
        .collect();
    shown
        .iter()
        .copied()
        .filter(|number| !covered.contains(number))
        .collect()
}

/// The reply with an `unrelated` verdict filled in for every shown candidate the reply
/// left out, and the warnings for them (strict, never fatal — the
/// filing goes on with the missing ones untouched and the receipt says so).
pub(super) fn fill_missing_verdicts(json: &mut FilingJson, missing: &[usize]) -> Vec<String> {
    let verdicts = json.verdicts.get_or_insert_with(Vec::new);
    let mut warnings = Vec::new();
    for number in missing {
        verdicts.push(filing::VerdictJson {
            item: *number,
            verdict: filing::Verdict::Unrelated,
            details: None,
            price: None,
            url: None,
            title: None,
            acquired: None,
            status: None,
            sensitive: false,
        });
        warnings.push(format!("no verdict for number {number}: kept as unrelated"));
    }
    warnings
}

/// The newest time each candidate was **stated**: the max `said_at` over its captures,
/// the apply time only when there are none. The date guard compares
/// against that, not against `updated_at` — the apply time: a message said while an
/// earlier one was still being filed is newer news than the item, and an item imported
/// today must not block later history. Every candidate's captures load in **one** query,
/// not one per candidate.
pub(super) async fn stated_at(
    deps: &Deps,
    candidates: &[Item],
) -> Result<BTreeMap<ItemId, Timestamp>, EngineError> {
    let capture_ids: Vec<CaptureId> = candidates
        .iter()
        .flat_map(|item| item.captures.iter().copied())
        .collect();
    let mut said_by: BTreeMap<CaptureId, Timestamp> = BTreeMap::new();
    for cap in deps.store.captures_by_ids(&capture_ids).await? {
        said_by.insert(cap.id, cap.input.said_at);
    }
    let mut stated_at: BTreeMap<ItemId, Timestamp> = BTreeMap::new();
    for item in candidates {
        let latest = item
            .captures
            .iter()
            .filter_map(|id| said_by.get(id))
            .max()
            .copied();
        stated_at.insert(item.id, latest.unwrap_or(item.updated_at));
    }
    Ok(stated_at)
}
