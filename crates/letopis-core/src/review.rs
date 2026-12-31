//! Review state: what the evening review remembers about each item.
//!
//! This is bookkeeping, not knowledge: it never enters the change log and `undo` does not
//! touch it. The card actions that change items themselves go through `apply`.

use crate::ids::ItemId;
use jiff::Timestamp;

/// How often one item was shown and skipped, when it is snoozed until, whether "Not now"
/// sent it to the background for good, and when it was last nudged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReviewState {
    /// The item this state belongs to.
    pub item: ItemId,
    /// How many times a review showed the item.
    pub shown: u32,
    /// How many times the user skipped it ("Not now") without answering.
    pub skips: u32,
    /// When the item was shown last, if ever.
    pub last_shown: Option<Timestamp>,
    /// The item is hidden from reviews until this time (snooze); afterwards its rhythm
    /// resumes.
    pub snoozed_until: Option<Timestamp>,
    /// "Not now" on an old item lowers its priority for good.
    pub background: bool,
    /// When Bayun last nudged the item: mentioned it once in a receipt because a
    /// capture touched it. `None` when never nudged. An item is nudged once ever — a woken
    /// item is no longer dormant, and an older one may be nudged again only after another 60
    /// idle days with `nudged_at` older than that window.
    pub nudged_at: Option<Timestamp>,
}

impl ReviewState {
    /// The state of an item no review has touched: all zero, not snoozed, not backgrounded,
    /// never nudged.
    pub fn new(item: ItemId) -> Self {
        Self {
            item,
            shown: 0,
            skips: 0,
            last_shown: None,
            snoozed_until: None,
            background: false,
            nudged_at: None,
        }
    }
}
