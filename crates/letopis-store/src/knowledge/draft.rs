//! What a `Create` or `Update` operation asks the store for: draft validation, the item a
//! draft becomes.

use jiff::Timestamp;
use letopis_core::{
    change::{ItemDraft, resolve_opt_id, stamp_dormant_since},
    error::StoreError,
    ids::{CaptureId, ItemId},
    item::Item,
};

use crate::time::truncate;

/// The item a `Create` draft asks for, validated. Its captures are the set's capture, if any;
/// an import draft's [`ImportInfo`](letopis_core::change::ImportInfo) adds the imported row's
/// own times and its capture link, which `ChangeSet::validate` has already refused
/// on any other run.
pub(crate) fn draft_item(
    draft: &ItemDraft,
    capture: Option<CaptureId>,
    created: &[Option<ItemId>],
    at: Timestamp,
) -> Result<Item, StoreError> {
    let at = truncate(at)?;
    let mut captures: Vec<CaptureId> = capture.into_iter().collect();
    let (mut created_at, mut updated_at) = (at, at);
    if let Some(info) = draft.import {
        created_at = truncate(info.created_at)?;
        updated_at = truncate(info.updated_at)?;
        if let Some(cap) = info.capture
            && !captures.contains(&cap)
        {
            captures.push(cap);
        }
    }
    let mut item = Item {
        id: ItemId::new(),
        kind: draft.kind,
        title: draft.title.clone(),
        body: draft.body.clone(),
        url: draft.url.clone(),
        price: draft.price.clone(),
        status: draft.status.unwrap_or_else(|| draft.kind.default_status()),
        strength: draft.strength,
        due: draft.due,
        due_time: draft.due_time,
        acquired: draft.acquired,
        warranty_until: draft.warranty_until,
        repeat: draft.repeat,
        waiting_on: draft.waiting_on.clone(),
        aliases: letopis_core::aliases::normalize(&draft.aliases),
        project: resolve_opt_id(draft.project.as_ref(), created)?,
        person: resolve_opt_id(draft.person.as_ref(), created)?,
        topics: draft.topics.clone(),
        provenance: draft.provenance,
        origin: draft.origin,
        dormant: draft.dormant,
        dormant_since: None,
        sensitivity: draft.sensitivity,
        captures,
        created_at,
        updated_at,
    };
    // a dormant create carries the marker from the start — an import keeps
    // the source's time, a new dormant item its creation time.
    stamp_dormant_since(&mut item, false, updated_at);
    item.validate().map_err(StoreError::Invalid)?;
    Ok(item)
}
