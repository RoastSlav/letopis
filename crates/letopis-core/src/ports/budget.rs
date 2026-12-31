//! The monthly budget gate: whether cloud model calls may go out,
//! and the once-a-month warning past 80% of the soft number. By
//! default there is no hard cap — price and log everything, warn at 80%;
//! a hard cap is opt-in.

use crate::model::{ModelCall, Role};
use async_trait::async_trait;

/// Why the monthly budget refused a cloud call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetRefusal {
    /// This month's spend has reached the cap — for a background role, the lower
    /// threshold `monthly_usd × (1 − background_reserve)`.
    OverCap,
    /// The month holds cloud calls nothing could price: the spend cannot be
    /// measured, so cloud calls are refused (fail-closed). Local calls stay
    /// allowed.
    Unmeasurable,
}

impl BudgetRefusal {
    /// The short reason, for the skip line the router records with the call.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OverCap => "over the budget cap",
            Self::Unmeasurable => "the month's spend cannot be measured",
        }
    }
}

/// The monthly budget gate. The router consults it before every
/// cloud call and notes every call it records; the engine's budget guard
/// implements it over the store, the chat gateway and the notifier.
#[async_trait]
pub trait BudgetGate: Send + Sync {
    /// Whether a cloud call for `role` may go out now: `None` when it may,
    /// `Some` with the reason when it may not. Local calls never ask — the
    /// budget only ever refuses cloud.
    async fn cloud_verdict(&self, role: Role) -> Option<BudgetRefusal>;
    /// Whether the monthly budget is enforced: with the hard cap
    /// on, the router also skips a cloud provider it cannot price before the
    /// call ("a provider that cannot be priced is not called"), because a
    /// call nothing could price makes the month unmeasurable and then every
    /// cloud call is refused. The default is `false` — a gate that says nothing
    /// about enforcement is not enforcing.
    fn enforcing(&self) -> bool {
        false
    }
    /// Notes one recorded call: the guard keeps the month's spend as a
    /// running total and checks the soft warning once per month. A failure inside
    /// is logged by the guard, never fatal to the call.
    async fn note_call(&self, call: &ModelCall);
}
