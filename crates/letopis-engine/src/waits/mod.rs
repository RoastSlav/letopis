//! Closing the target meets the wait: when a run closes an item, every
//! live item that waits for it — by a [`Relation::WaitsFor`] link — gets the met
//! record, the same update the filing's "met" numbers write ([`crate::focus::WAITING_MET_REASON`]),
//! in the same run. One shared helper, not one per path: the filing (with its `acquired`
//! verdict), the check step, the card's Done and Not doing it, a plan apply and an
//! accepted proposal all close through [`record_met`]. One place decides, when the set
//! is complete: [`record_met`] first gives a `waits_for` link the
//! condition of the first target that stays open after the set — a condition the message
//! or the plan worded itself, and a stored condition, stand — then the met records: a
//! target the set ends now (live before it, not live after) meets the wait that was
//! about it, and only a **stored** waiter — linked and waiting before the set — has one
//! to meet (a link the set itself makes stores the link, nothing
//! else; the source never waited, so nothing ended for it). The record **clears** the
//! condition (a met wait is no longer waiting): the change
//! log keeps the old condition as the before-image and `/undo` restores it; the
//! waits_for link stays as history. The receipt's `↺` line and the review/morning
//! ranking read the records back with [`crate::focus::waiting_met`].
//!
//! Split for R7: [`conditions`] is step (a), the condition a link gives; [`records`] is
//! step (b), the met records and their helpers.

mod conditions;
mod records;

pub use records::MetRecord;

use crate::deps::Deps;
use crate::error::EngineError;
use crate::focus::WAITING_MET_REASON;
use letopis_core::change::{ChangeOp, ChangeSet, ItemPatch};

/// One place decides, when the set is complete: first the condition
/// a `waits_for` link gives ([`conditions::set_link_conditions`]), then the met records
/// ([`records::met_records`]). The records go into `set` itself — updates carrying
/// [`WAITING_MET_REASON`] that clear the condition (a met wait is no longer waiting; the before-image keeps it for `/undo`) — so the link, its
/// condition, the closure and its met land in one run, one `/undo` takes them back, and
/// the change log remembers. Returns the records, for the receipt and the card reply.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub async fn record_met(deps: &Deps, set: &mut ChangeSet) -> Result<Vec<MetRecord>, EngineError> {
    conditions::set_link_conditions(deps, set).await?;
    let records = records::met_records(deps, set).await?;
    for record in &records {
        set.ops.push(ChangeOp::Update {
            id: record.item,
            patch: ItemPatch {
                dormant: Some(record.dormant),
                waiting_on: Some(None),
                ..ItemPatch::default()
            },
            reason: format!("{WAITING_MET_REASON}{}", record.met.waiting_on),
        });
    }
    Ok(records)
}
