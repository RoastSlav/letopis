//! Balances and transactions: wire shapes and their mapping. Amounts are decimal strings,
//! parsed exactly (never floats) and signed by the credit/debit indicator.

use std::str::FromStr;

use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::Value;

use super::types::{iban_hash, mask_iban};
use crate::provider::{Balance, ProviderError, ProviderTransaction, TxStatus};

#[derive(Deserialize)]
pub(super) struct WireBalances {
    #[serde(default)]
    pub(super) balances: Vec<Value>,
}

#[derive(Deserialize)]
pub(super) struct WireTransactions {
    #[serde(default)]
    pub(super) transactions: Vec<Value>,
    pub(super) continuation_key: Option<String>,
}

#[derive(Deserialize)]
struct WireAmount {
    amount: String,
    currency: String,
}

#[derive(Deserialize)]
struct WireBalance {
    balance_amount: WireAmount,
    #[serde(default)]
    balance_type: String,
    reference_date: Option<String>,
}

#[derive(Deserialize)]
struct WireParty {
    name: Option<String>,
}

#[derive(Deserialize)]
struct WireAccountRef {
    iban: Option<String>,
}

#[derive(Deserialize)]
struct WireTransaction {
    transaction_amount: WireAmount,
    credit_debit_indicator: String,
    status: Option<String>,
    entry_reference: Option<String>,
    booking_date: Option<Date>,
    value_date: Option<Date>,
    transaction_date: Option<Date>,
    creditor: Option<WireParty>,
    debtor: Option<WireParty>,
    creditor_account: Option<WireAccountRef>,
    debtor_account: Option<WireAccountRef>,
    #[serde(default)]
    remittance_information: Vec<String>,
}

fn shape() -> ProviderError {
    ProviderError::Invalid("the answer did not have the expected shape".into())
}

fn decimal(text: &str) -> Result<Decimal, ProviderError> {
    Decimal::from_str(text.trim()).map_err(|_| shape())
}

/// Maps one balance entry; the entry itself is kept as `raw`.
pub(super) fn balance(mut raw: Value) -> Result<Balance, ProviderError> {
    let wire: WireBalance = serde_json::from_value(raw.clone()).map_err(|_| shape())?;
    mask_ibans(&mut raw);
    Ok(Balance {
        kind_raw: wire.balance_type,
        amount: decimal(&wire.balance_amount.amount)?,
        currency: wire.balance_amount.currency,
        // A date, or a date-time: the first ten characters are the day.
        reference_date: wire
            .reference_date
            .and_then(|d| d.get(..10).and_then(|day| day.parse().ok())),
        raw,
    })
}

/// Masks, anywhere in `value`, every `iban` string and every `identification` string inside
/// an `other` object: the full account identifier never leaves the adapter.
pub(super) fn mask_ibans(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                match (key.as_str(), child) {
                    ("iban", Value::String(text)) => *text = mask_iban(text),
                    ("other", Value::Object(other)) => {
                        if let Some(Value::String(text)) = other.get_mut("identification") {
                            *text = mask_iban(text);
                        }
                        for inner in other.values_mut() {
                            mask_ibans(inner);
                        }
                    }
                    (_, child) => mask_ibans(child),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(mask_ibans),
        _ => {}
    }
}

/// Maps one transaction entry.
pub(super) fn transaction(mut raw: Value) -> Result<ProviderTransaction, ProviderError> {
    let wire: WireTransaction = serde_json::from_value(raw.clone()).map_err(|_| shape())?;
    let parsed = decimal(&wire.transaction_amount.amount)?;
    let debit = wire.credit_debit_indicator == "DBIT";
    let amount = if debit { -parsed.abs() } else { parsed };
    // The other party: who was paid for a debit, who paid for a credit.
    let (party, account) = if debit {
        (wire.creditor, wire.creditor_account)
    } else {
        (wire.debtor, wire.debtor_account)
    };
    let status = match wire.status.as_deref() {
        Some("BOOK") => TxStatus::Booked,
        Some("PDNG") => TxStatus::Pending,
        _ => TxStatus::Other,
    };
    mask_ibans(&mut raw);
    Ok(ProviderTransaction {
        entry_reference: wire.entry_reference,
        status,
        booking_date: wire.booking_date,
        value_date: wire.value_date,
        transaction_date: wire.transaction_date,
        amount,
        currency: wire.transaction_amount.currency,
        counterparty: party.and_then(|p| p.name),
        counterparty_iban_hash: account.and_then(|a| a.iban).map(|i| iban_hash(&i)),
        description: wire.remittance_information.join(" "),
        raw,
    })
}
