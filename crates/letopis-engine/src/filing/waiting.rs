//! Step 4 of the filing translation: the waiting-on conditions the message met. Each filing step lives in its own file.

use super::{FACT_CAP, FilingError, FilingJson, MetWaiting, Summary};
use crate::context::FilingContext;
use crate::focus::WAITING_MET_REASON;
use letopis_core::change::{ChangeOp, ItemPatch};
use letopis_core::ids::ItemId;
use std::collections::BTreeSet;

use super::build::Builder;

/// Step 4: waiting-on conditions the message met. Each met number names the
/// WAITING ON entry with that number — an item already in the numbered list keeps
/// its own number, the others continue after the last item number — so one number
/// maps to one waiting item (rule R12: the data lives next to the line, never
/// re-parsed from it). A number the entries do not have is an error, so the pass
/// can ask for a repair (R13): one that names a listed item is
/// [`FilingError::NotWaitingNumber`] (the item is not waiting), 0 or one above the
/// list is [`FilingError::UnknownNumber`].
///
/// The record **clears** the condition (a met wait is no
/// longer waiting): each met item is recorded as an update carrying the reason
/// [`WAITING_MET_REASON`], so the change log remembers it and the ranking reads it back
/// for the next few days. The old condition stays in the log as the before-image, and
/// `/undo` restores it. The store refuses an empty patch, so the record also sets the
/// item's dormant flag to itself.
pub(super) fn waiting(
    json: &FilingJson,
    ctx: &FilingContext,
    b: &mut Builder,
    summary: &mut Summary,
) -> Result<(), FilingError> {
    let mut recorded: BTreeSet<ItemId> = BTreeSet::new();
    for &number in &json.met {
        let entry = ctx
            .waiting
            .iter()
            .find(|entry| entry.number == number)
            .ok_or(if (1..=ctx.items.len()).contains(&number) {
                FilingError::NotWaitingNumber(number)
            } else {
                FilingError::UnknownNumber(number)
            })?;
        if !recorded.insert(entry.id) {
            continue;
        }
        let condition = crate::text::cut(&entry.waiting_on, FACT_CAP);
        b.push(ChangeOp::Update {
            id: entry.id,
            patch: ItemPatch {
                dormant: Some(entry.dormant),
                waiting_on: Some(None),
                ..ItemPatch::default()
            },
            reason: format!("{WAITING_MET_REASON}{condition}"),
        });
        summary.met.push(MetWaiting {
            title: entry.title.clone(),
            waiting_on: condition,
        });
    }
    Ok(())
}
