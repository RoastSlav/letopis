//! Contract: applying change sets, by op family: `create` (Create ops and
//! set atomicity), `update` (Update ops, aliases, the confirmed refusal, recurrence)
//! and `structure` (Remove, MergeTopics, Link). The
//! shared helpers (`one`, `update`) live in `super`; `apply_ops` and the time constants
//! live in the contract root.

mod create;
mod structure;
mod time;
mod update;

pub use create::*;
pub use structure::*;
pub use time::*;
pub use update::*;
