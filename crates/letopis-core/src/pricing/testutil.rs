//! Test-only helpers shared by the pricing tests: the price table the
//! lookup tests build over. One copy for the module and the LiteLLM parser tests, so
//! the table shape stays in one place. Test-only by design: the module compiles under
//! `cfg(test)` only.

use super::{ModelPrices, PriceTable};

/// A price table from (model, price) pairs.
pub fn table(entries: &[(&str, ModelPrices)]) -> PriceTable {
    PriceTable(
        entries
            .iter()
            .map(|(model, price)| (model.to_string(), *price))
            .collect(),
    )
}
