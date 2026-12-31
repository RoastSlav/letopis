//! Quality metrics: what happened to the items the model runs filed.

use jiff::civil::Date;

/// One week's correction metrics for one (role, model): of the items the attributed
/// model runs of that role and model created in the ISO week, how many the user
/// edited within 7 days and how many were undone or removed. `kept` is what the
/// table derives: `created - edited - undone` (an item untouched for 7 days).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorrectionWeek {
    /// The model role that filed the items (`quick_pass`, `check`).
    pub role: String,
    /// The model id that filed them.
    pub model: String,
    /// The Monday of the ISO week (UTC), the week the items were created in.
    pub week: Date,
    /// Items the runs created.
    pub created: u32,
    /// Of those, items the user edited within 7 days (a filing run from a later
    /// message or a user run; review-card answers do not count).
    pub edited: u32,
    /// Of those, items undone or removed within 7 days.
    pub undone: u32,
}
