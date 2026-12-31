//! The price helpers of the answer step: the price as it is stored on an item, and the
//! run that stores the prices found on fetched pages. The fetching itself is the
//! `fetch_links` tool
//! (`tools/fetch_links.rs`): the model asks for the links, the engine fetches and
//! stores what it finds — no word lists decide when prices are wanted.

use crate::deps::Deps;
use crate::error::EngineError;
use letopis_core::change::{ChangeOp, ChangeSet, FILING_UNDONE_CONFLICT, ItemPatch, RunKind};
use letopis_core::error::StoreError;
use letopis_core::ids::{CaptureId, ItemId};
use letopis_core::web_page::Price;
use std::collections::BTreeMap;

/// The price as it is stored on the item: the amount as the page writes it, with the
/// currency when the page gives one — always with the currency (
/// prices without it).
pub(crate) fn format_price(price: &Price) -> String {
    match &price.currency {
        Some(currency) => format!("{} {}", price.amount, currency),
        None => price.amount.clone(),
    }
}

/// Stores the found prices (item → the price text to store) the way the price
/// prefetch always stored them: one logged, undoable change set of
/// kind [`RunKind::Answer`] — the engine's work while answering, not the user's
/// — tied to the capture being answered, one `Update` per item.
/// Called by the `fetch_links` tool; the caller decides the candidates (an item that
/// already has a price is never one — a user-stated price is never overwritten).
///
/// Returns whether the prices were stored: `false` when the filing of the capture
/// being answered was undone and the run was refused (logged, the answer still goes
/// out) — the tool tells the model the truth from it.
///
/// # Errors
///
/// [`EngineError::Store`] when the change set could not be applied.
pub(crate) async fn store_prices(
    deps: &Deps,
    capture: Option<CaptureId>,
    found: &BTreeMap<ItemId, String>,
) -> Result<bool, EngineError> {
    let ops = found
        .iter()
        .map(|(id, price)| ChangeOp::Update {
            id: *id,
            patch: ItemPatch {
                price: Some(Some(price.clone())),
                ..ItemPatch::default()
            },
            reason: format!("price {price} found on the item's link while answering"),
        })
        .collect();
    let set = ChangeSet {
        run: RunKind::Answer,
        capture,
        ops,
        role: None,
        model: None,
    };
    match deps.store.apply(set, deps.clock.now()).await {
        Ok(_) => Ok(true),
        // the filing of this message was undone — the price run is
        // refused; log it and carry on, the answer still goes out.
        Err(StoreError::Conflict(e)) if e == FILING_UNDONE_CONFLICT => {
            tracing::warn!(error = %e, "the filing was undone; the prices were not stored");
            Ok(false)
        }
        Err(e) => Err(EngineError::Store(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A price is always rendered with its currency — the amount and
    /// the currency together, never a bare number when a currency is known.
    #[test]
    fn a_price_is_rendered_with_its_currency() {
        let priced = Price {
            amount: "122.2".to_string(),
            currency: Some("EUR".to_string()),
        };
        assert_eq!(format_price(&priced), "122.2 EUR");
        let bgd = Price {
            amount: "79".to_string(),
            currency: Some("BGN".to_string()),
        };
        assert_eq!(format_price(&bgd), "79 BGN");
        // A page that gives no currency has none to show — the amount alone.
        let bare = Price {
            amount: "50".to_string(),
            currency: None,
        };
        assert_eq!(format_price(&bare), "50");
    }
}
