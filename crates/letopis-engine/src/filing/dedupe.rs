//! Same title, same kind → the stored item, not a new one. While the
//! change set is built, a new item that is the same thing as a **live** NUMBERED item —
//! the same kind, the same title after trimming and case folding, nothing else, never
//! fuzzy — is not created: it is deferred and resolved after the `updates` and verdict
//! steps. There the stored item this filing already changed keeps that change and the
//! new item is dropped; an untouched one takes the new item's fields (details, due,
//! due_time, price, url, waiting_on) as an update of the stored item. A closed item is not live,
//! so a new item of the same name creates beside it. Different kinds are left alone —
//! telling them apart is the check step's job.

use super::build::Builder;
use super::json::{FilingJson, NewItemJson};
use super::{BODY_CAP, FACT_CAP, Summary, parse_due, text, url_was_shown};
use jiff::tz::TimeZone;
use letopis_core::capture::Capture;
use letopis_core::change::{ChangeOp, ItemPatch};
use letopis_core::item::{Item, ItemKind};

/// The live numbered item this new item is the same thing as: the same kind and the
/// same title after trimming and case folding — exact matching only (out of
/// scope: no fuzzy matching, no word lists, no synonyms). Only a live item matches
/// ([`ItemStatus::is_live`](letopis_core::item::ItemStatus::is_live)): a closed item
/// (done, dropped, …) never takes the new item's fields — the new item creates beside
/// it.
pub(super) fn duplicate_of<'a>(
    kind: ItemKind,
    title: &str,
    candidates: &'a [Item],
) -> Option<&'a Item> {
    let folded = title.trim().to_lowercase();
    candidates.iter().find(|item| {
        item.status.is_live() && item.kind == kind && item.title.trim().to_lowercase() == folded
    })
}

/// Resolves the new items [`super::items`] deferred as duplicates of a numbered item,
/// after the `updates` and verdict steps ran: an item this filing already changed keeps
/// that change and the new item is dropped; an untouched one takes the new item's fields
/// as an update of the stored item. An `unrelated` verdict changes nothing, so it leaves
/// the item untouched and the new item still becomes the update. Every
/// drop or conversion is logged at info level, never a receipt warning.
pub(super) fn resolve(
    b: &mut Builder,
    json: &FilingJson,
    capture: &Capture,
    candidates: &[Item],
    tz: &TimeZone,
    summary: &mut Summary,
) {
    let pending = std::mem::take(&mut b.duplicates);
    for (index, id) in pending {
        let Some(item) = json.items.get(index) else {
            continue;
        };
        let Some(stored) = candidates.iter().find(|item| item.id == id) else {
            continue;
        };
        if b.touched.contains(&id) {
            // The new item is dropped, but a flag on it still protects the stored one.
            // A merged duplicate is a filing of the stored thing, not a repeat marked
            // evidence: the model filed it as something to store, and that filing
            // stands as this filing's change even when its fields are empty — a bare
            // title gives an empty patch — so `changes` is `true`.
            b.raise_touched(stored, item.sensitive, true, &mut summary.updated);
            tracing::info!(
                title = %stored.title,
                "the new item is the same thing as a stored item this filing already changed; dropped"
            );
            continue;
        }
        let patch = patch(item, stored, capture, tz, b);
        if patch.is_empty() {
            tracing::info!(
                title = %stored.title,
                "the new item duplicates a stored item and carries nothing to change; dropped"
            );
            continue;
        }
        tracing::info!(
            title = %stored.title,
            "the new item is the same thing as a stored item; its fields update the stored one"
        );
        b.push(ChangeOp::Update {
            id,
            patch,
            reason: format!("the same thing is already stored as \"{}\"", stored.title),
        });
        b.touched.insert(id);
        summary.updated.push(stored.title.clone());
    }
}

/// The update the new item's fields make on the stored item: details, due, due_time,
/// price, url and waiting_on — exactly the fields names, plus the time of
/// day that reads with the date. A url the model was not shown is dropped with a
/// warning, as every other url is (R12).
fn patch(
    item: &NewItemJson,
    stored: &Item,
    capture: &Capture,
    tz: &TimeZone,
    b: &mut Builder,
) -> ItemPatch {
    let mut patch = ItemPatch::default();
    if let Some(details) = text(item.details.as_deref()) {
        patch.body = Some(crate::text::cut(&details, BODY_CAP));
    }
    patch.due = item
        .due
        .as_ref()
        .and_then(|due| parse_due(due, &item.title, capture.input.said_at, tz))
        .map(Some);
    // A time of day rides with its date, as an update's does (numbered.rs): the new
    // item's date, or the one the stored duplicate already has.
    if let Some(time) = item.due_time {
        let has_date = match &patch.due {
            Some(due) => due.is_some(),
            None => stored.due.is_some(),
        };
        if has_date {
            patch.due_time = Some(Some(time));
        } else {
            tracing::warn!(
                title = %item.title,
                "dropped a time of day that has no date to sit on"
            );
        }
    }
    if let Some(price) = text(item.price.as_deref()) {
        patch.price = Some(Some(price));
    }
    if let Some(url) = text(item.url.as_deref()) {
        if url_was_shown(&url, capture) {
            patch.url = Some(Some(url));
        } else {
            tracing::warn!(url, "dropped a URL the model was not shown");
            b.warnings
                .push(format!("dropped a link that was not in the message: {url}"));
        }
    }
    if let Some(waiting) = text(item.waiting_on.as_deref()) {
        patch.waiting_on = Some(Some(crate::text::cut(&waiting, FACT_CAP)));
    }
    // A flagged new item that merges into a stored one raises the stored one.
    let changes = !patch.is_empty();
    b.raise_stored(&mut patch, stored, item.sensitive, changes);
    patch
}
