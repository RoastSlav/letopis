//! Typed identifiers. All are UUID v7, so they sort by creation time.

use serde::{Deserialize, Serialize};
use std::fmt;
use uuid::Uuid;

macro_rules! id_type {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub Uuid);

        impl $name {
            /// A new, time-ordered id.
            pub fn new() -> Self {
                Self(Uuid::now_v7())
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }

        impl std::str::FromStr for $name {
            type Err = uuid::Error;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Uuid::parse_str(s).map(Self)
            }
        }
    };
}

id_type!(
    /// A capture: one message as it arrived.
    CaptureId
);
id_type!(
    /// An item: one piece of knowledge.
    ItemId
);
id_type!(
    /// One applied change set (a run of the filing step, the check, tidy, an undo…).
    RunId
);
id_type!(
    /// One operation inside a run, as recorded in the change log.
    ChangeId
);
id_type!(
    /// An API client: one named caller of the HTTP API.
    ApiClientId
);
id_type!(
    /// A learned preference.
    PreferenceId
);
id_type!(
    /// A conversation turn.
    TurnId
);
id_type!(
    /// A queued job.
    JobId
);
id_type!(
    /// A collection: a named set of items the tidy pass groups.
    CollectionId
);
id_type!(
    /// A proposal: a dreaming finding the user decides through a card.
    ProposalId
);
id_type!(
    /// A golden case: a correction saved as a test.
    GoldenCaseId
);
id_type!(
    /// A standing page: a derived view answering one question.
    PageId
);
id_type!(
    /// One block of a page: one piece of text citing the items behind it.
    BlockId
);
id_type!(
    /// One ask of the attention ledger: a card with answer buttons, sent and answered.
    AskId
);
