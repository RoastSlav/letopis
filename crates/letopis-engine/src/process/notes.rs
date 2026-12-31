//! Resolving an applied run's created items for the receipt. The change log gives each
//! create's draft (kind, title, due, person, project); the person and project refs are
//! resolved to titles through the store.

use crate::deps::Deps;
use crate::error::EngineError;
use crate::receipt::CreatedNote;
use letopis_core::change::{AppliedRun, ChangeOp, ItemRef};
use letopis_core::ids::ItemId;
use letopis_core::item::Sensitivity;
use std::collections::HashMap;

/// The created items of an applied run, as the receipt shows them.
///
/// `level` is the capture's own sensitivity: only items raised above it are marked.
///
/// # Errors
///
/// [`EngineError::Store`] when the change log or the title lookup fails.
pub async fn created_notes(
    deps: &Deps,
    run: &AppliedRun,
    level: Sensitivity,
) -> Result<Vec<CreatedNote>, EngineError> {
    let records = deps.store.run_changes(run.run).await?;
    let mut notes: Vec<CreatedNote> = Vec::new();
    // (note index, person?, item id to resolve) for every ref to look up.
    let mut wanted: Vec<(usize, bool, Option<ItemId>)> = Vec::new();
    for record in &records {
        let ChangeOp::Create { draft, .. } = &record.op else {
            continue;
        };
        let index = notes.len();
        notes.push(CreatedNote {
            kind: draft.kind,
            title: draft.title.clone(),
            due: draft.due,
            due_time: draft.due_time,
            person: None,
            project: None,
            // Raised above the capture's own level: the lock marks only what this
            // filing made sensitive, not everything in a sensitive capture.
            sensitive: draft.sensitivity == Sensitivity::Sensitive
                && level != Sensitivity::Sensitive,
        });
        if let Some(r) = &draft.person {
            wanted.push((index, true, ref_to_id(r, run)));
        }
        if let Some(r) = &draft.project {
            wanted.push((index, false, ref_to_id(r, run)));
        }
    }
    if wanted.is_empty() {
        return Ok(notes);
    }
    let ids: Vec<ItemId> = wanted.iter().filter_map(|(_, _, id)| *id).collect();
    let titles: HashMap<ItemId, String> = deps
        .store
        .items_by_id(&ids)
        .await?
        .into_iter()
        .map(|item| (item.id, item.title))
        .collect();
    for (index, is_person, id) in wanted {
        let Some(id) = id else { continue };
        let Some(title) = titles.get(&id) else {
            continue;
        };
        let note = &mut notes[index];
        if is_person {
            note.person = Some(title.clone());
        } else {
            note.project = Some(title.clone());
        }
    }
    Ok(notes)
}

/// The item id a ref points at: an existing item directly, a new item through the run.
fn ref_to_id(r: &ItemRef, run: &AppliedRun) -> Option<ItemId> {
    match r {
        ItemRef::Existing(id) => Some(*id),
        ItemRef::New(op_index) => run.created(*op_index),
    }
}
