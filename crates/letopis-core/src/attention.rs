//! The attention ledger: what Bayun asked the user, and how they answered.
//!
//! Every card with answer buttons — review, proposal, event, fade, wait — goes on the
//! record when it is sent and gets its answer when the button is pressed. Receipts and
//! their Undo are not asks. Bookkeeping like the review state: never in the change log,
//! never undone.

use crate::chat::MessageRef;
use crate::ids::{AskId, ItemId, ProposalId};
use jiff::Timestamp;

/// The surfaces an ask can come from: the one Rust enum behind the `asks` table's
/// `surface` column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AskSurface {
    /// The evening review's cards.
    Review,
    /// Proposal decision cards.
    Proposal,
    /// Event cards.
    Event,
    /// Fade cards.
    Fade,
    /// Wait cards.
    Wait,
}

impl AskSurface {
    /// Every surface, in the order the table stores them.
    pub const ALL: [AskSurface; 5] = [
        AskSurface::Review,
        AskSurface::Proposal,
        AskSurface::Event,
        AskSurface::Fade,
        AskSurface::Wait,
    ];

    /// The value the `asks` table stores.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Review => "review",
            Self::Proposal => "proposal",
            Self::Event => "event",
            Self::Fade => "fade",
            Self::Wait => "wait",
        }
    }
}

/// One ask: a card with answer buttons, sent at `asked_at`, answered (or not) since.
#[derive(Debug, Clone, PartialEq)]
pub struct Ask {
    /// The ask's id.
    pub id: AskId,
    /// Which surface sent it.
    pub surface: AskSurface,
    /// The item it is about, when it is about an item.
    pub subject_item: Option<ItemId>,
    /// The proposal it is about, when it is about a proposal.
    pub subject_proposal: Option<ProposalId>,
    /// The chat message the card went out as, when known: its channel and id (an ask must know its chat, not only the message number). An ask recorded
    /// before the app chat keeps its message id with an empty channel: which platform it
    /// came from is not known.
    pub chat_message: Option<MessageRef>,
    /// When the card went out.
    pub asked_at: Timestamp,
    /// When the button was pressed, if ever.
    pub answered_at: Option<Timestamp>,
    /// The button's action name, when answered.
    pub answer: Option<String>,
    /// When the ask stops counting, if it does.
    pub expires_at: Option<Timestamp>,
}

/// One ask to record: the surface, its subject, the message and its expiry.
#[derive(Debug, Clone, PartialEq)]
pub struct NewAsk {
    /// Which surface sends it.
    pub surface: AskSurface,
    /// The item, when it is about an item.
    pub subject_item: Option<ItemId>,
    /// The proposal, when it is about a proposal.
    pub subject_proposal: Option<ProposalId>,
    /// The chat message the card went out as: its channel and id.
    pub chat_message: Option<MessageRef>,
    /// When the ask stops counting, if it does.
    pub expires_at: Option<Timestamp>,
}

impl NewAsk {
    /// An ask from `surface` about `subject_item`.
    pub fn item(surface: AskSurface, subject_item: ItemId) -> Self {
        Self {
            surface,
            subject_item: Some(subject_item),
            subject_proposal: None,
            chat_message: None,
            expires_at: None,
        }
    }

    /// An ask from `surface` about `subject_proposal`.
    pub fn proposal(surface: AskSurface, subject_proposal: ProposalId) -> Self {
        Self {
            surface,
            subject_item: None,
            subject_proposal: Some(subject_proposal),
            chat_message: None,
            expires_at: None,
        }
    }
}
