//! Parsing the public LiteLLM price list (`model_prices_and_context_window.json`)
//! into the stored table. The file is untrusted: a malformed or runaway
//! entry is skipped whole, never stored.

use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::{ModelPrices, PriceTable};

/// The parsed LiteLLM table as it is stored in `kv` under `pricing:litellm`, with the
/// time it was fetched.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredPrices {
    /// When the list was fetched (the refresh job's `Clock` time).
    pub fetched_at: Timestamp,
    /// The parsed table: model id to per-million-tokens prices.
    pub models: PriceTable,
}

/// The most models a parsed table keeps: the public list holds a few
/// hundred; the cap keeps a broken or hostile file from growing the stored value
/// without bound.
pub const MAX_TABLE_MODELS: usize = 20_000;

/// The outcome of parsing a price list.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedPrices {
    /// The parsed table.
    pub table: PriceTable,
    /// Whether the table filled before the end of the file (entries were dropped;
    /// the refresh logs a warning with the count).
    pub capped: bool,
}

/// The parse with an explicit cap: tests inject a small one.
#[must_use]
pub fn parse_litellm_prices_capped(bytes: &[u8], cap: usize) -> ParsedPrices {
    // The top level must be an object of model id to typed entry; anything else (or
    // JSON that is not there at all) parses to an empty table, which the refresh
    // treats as a failure and keeps the previous table for. Each entry is deserialized
    // on its own: an entry that is not an object reads as no cost
    // fields and is skipped, so one malformed entry cannot wipe the table.
    let Ok(entries) = serde_json::from_slice::<BTreeMap<String, RawEntry>>(bytes) else {
        return ParsedPrices {
            table: PriceTable::default(),
            capped: false,
        };
    };
    let mut table = BTreeMap::new();
    let mut capped = false;
    for (model, entry) in entries {
        // The table is full and there is an entry left: stop, and say so.
        if table.len() >= cap {
            capped = true;
            break;
        }
        let model = model.trim();
        if model.is_empty() {
            continue;
        }
        // Only the two cost fields are read; everything else in the entry is
        // ignored. A malformed field makes the entry untrustworthy: skip it whole
        // (R13).
        if matches!(entry.input_cost_per_token, CostField::Malformed)
            || matches!(entry.output_cost_per_token, CostField::Malformed)
        {
            continue;
        }
        let input = entry.input_cost_per_token.value();
        let output = entry.output_cost_per_token.value();
        if input.is_none() && output.is_none() {
            continue;
        }
        // USD per token × 1,000,000 is USD per million tokens. A price that is not
        // finite (1e303 × 1e6 is infinity, which serde stores as `null` and the
        // router then cannot read back), negative, or runaway is not a price: skip
        // the entry rather than store a table nobody can use.
        let input_per_mtok = input.unwrap_or(0.0) * 1_000_000.0;
        let output_per_mtok = output.unwrap_or(0.0) * 1_000_000.0;
        if !plausible(input_per_mtok) || !plausible(output_per_mtok) {
            continue;
        }
        table.insert(
            model.to_string(),
            ModelPrices {
                input_per_mtok,
                output_per_mtok,
            },
        );
    }
    ParsedPrices {
        table: PriceTable(table),
        capped,
    }
}

/// The most a per-million-tokens price may be: $10,000. The dearest public model is
/// far below it; a value above it is a broken or hostile entry.
const MAX_PER_MTOK: f64 = 10_000.0;

/// Whether a per-million-tokens price is usable: finite, not negative, not runaway.
fn plausible(per_mtok: f64) -> bool {
    per_mtok.is_finite() && (0.0..=MAX_PER_MTOK).contains(&per_mtok)
}

/// One LiteLLM entry as the parse needs it: only the two
/// cost fields; everything else in the file is ignored. An entry that is not an
/// object reads as no cost fields and is skipped — one malformed entry cannot wipe
/// the table.
struct RawEntry {
    /// The entry's `input_cost_per_token`.
    input_cost_per_token: CostField,
    /// The entry's `output_cost_per_token`.
    output_cost_per_token: CostField,
}

impl<'de> Deserialize<'de> for RawEntry {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        let object = value.as_object();
        let field = |name: &str| match object.and_then(|object| object.get(name)) {
            Some(value) => CostField::from_value(value.clone()),
            None => CostField::Absent,
        };
        Ok(Self {
            input_cost_per_token: field("input_cost_per_token"),
            output_cost_per_token: field("output_cost_per_token"),
        })
    }
}

/// One cost field of a LiteLLM entry: absent, a finite non-negative number, or
/// malformed (present but not that). Reading a field never fails: a field that is
/// not a number becomes [`CostField::Malformed`], and the entry is skipped.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
enum CostField {
    /// The field is not in the entry.
    #[default]
    Absent,
    /// The field is a finite, non-negative number.
    Value(f64),
    /// The field is there but is not a finite, non-negative number.
    Malformed,
}

impl CostField {
    /// The number, when there is one.
    fn value(self) -> Option<f64> {
        match self {
            Self::Value(value) => Some(value),
            Self::Absent | Self::Malformed => None,
        }
    }

    /// The field out of a JSON value: a finite, non-negative number is a value;
    /// anything else is malformed.
    fn from_value(value: serde_json::Value) -> Self {
        match value
            .as_f64()
            .filter(|value| value.is_finite() && *value >= 0.0)
        {
            Some(number) => Self::Value(number),
            None => Self::Malformed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pricing::ModelPrices;
    use crate::pricing::testutil::table;
    use serde_json::json;

    fn prices(input: f64, output: f64) -> ModelPrices {
        ModelPrices {
            input_per_mtok: input,
            output_per_mtok: output,
        }
    }

    /// The LiteLLM file is untrusted: good entries parse, malformed ones are skipped.
    #[test]
    fn a_malformed_entry_is_skipped() {
        let value = json!({
            "gpt-4o": {
                "input_cost_per_token": 2.5e-6,
                "output_cost_per_token": 1e-5,
                "max_input_tokens": 128000
            },
            "broken-strings": {
                "input_cost_per_token": "cheap",
                "output_cost_per_token": "very"
            },
            "broken-negative": {
                "input_cost_per_token": -1.0
            },
            "broken-mixed": {
                "input_cost_per_token": "x",
                "output_cost_per_token": 1.0
            },
            "no-costs": {
                "max_input_tokens": 1000
            },
            "not-an-object": 42,
            "": {
                "input_cost_per_token": 1.0
            }
        });
        let parsed =
            parse_litellm_prices_capped(&serde_json::to_vec(&value).unwrap(), MAX_TABLE_MODELS);
        assert_eq!(
            parsed.table.len(),
            1,
            "only the good entry survives: {parsed:?}"
        );
        let price = parsed.table.get("gpt-4o").expect("the good entry");
        assert!((price.input_per_mtok - 2.5).abs() < 1e-9);
        assert!((price.output_per_mtok - 10.0).abs() < 1e-9);
        // An entry with only one side keeps the other at zero.
        assert_eq!(
            parse_litellm_prices_capped(b"{}", MAX_TABLE_MODELS)
                .table
                .len(),
            0
        );
    }

    /// A hostile entry — a per-token price that overflows to infinity
    /// when converted, a negative one, a runaway one — is skipped whole; the good
    /// entries parse, and the stored table reads back through serde (the router's
    /// path): an `inf` would serialize as `null` and break every read.
    #[test]
    fn hostile_prices_are_skipped_and_the_table_reads_back() {
        let value = json!({
            "gpt-4o": { "input_cost_per_token": 2.5e-6, "output_cost_per_token": 1e-5 },
            "overflow": { "input_cost_per_token": 1e303, "output_cost_per_token": 1e-5 },
            "negative": { "input_cost_per_token": -1e-6 },
            "runaway": { "input_cost_per_token": 0.1, "output_cost_per_token": 1e-5 }
        });
        let parsed =
            parse_litellm_prices_capped(&serde_json::to_vec(&value).unwrap(), MAX_TABLE_MODELS);
        assert_eq!(parsed.table.len(), 1, "only the good entry survives");
        assert!(parsed.table.get("gpt-4o").is_some());

        let stored = StoredPrices {
            fetched_at: "2026-12-09T04:00:00Z".parse().unwrap(),
            models: parsed.table,
        };
        let back: StoredPrices =
            serde_json::from_value(serde_json::to_value(&stored).unwrap()).unwrap();
        assert_eq!(back.models.len(), 1);
        assert!(back.models.get("gpt-4o").is_some());
    }

    /// A non-object body parses to an empty table instead of failing.
    #[test]
    fn a_non_object_body_is_an_empty_table() {
        assert!(
            parse_litellm_prices_capped(br#""nope""#, MAX_TABLE_MODELS)
                .table
                .is_empty()
        );
        assert!(
            parse_litellm_prices_capped(b"null", MAX_TABLE_MODELS)
                .table
                .is_empty()
        );
        // JSON that is not there at all, too.
        assert!(
            parse_litellm_prices_capped(b"<html>not json</html>", MAX_TABLE_MODELS)
                .table
                .is_empty()
        );
    }

    /// The cap stops the parse and says so; a file that fits is not
    /// "capped". The default cap is 20,000.
    #[test]
    fn the_cap_stops_the_parse_and_says_so() {
        assert_eq!(MAX_TABLE_MODELS, 20_000);
        let value = json!({
            "a": { "input_cost_per_token": 1e-6 },
            "b": { "input_cost_per_token": 2e-6 },
            "c": { "input_cost_per_token": 3e-6 },
            "d": { "input_cost_per_token": 4e-6 }
        });
        let bytes = serde_json::to_vec(&value).unwrap();
        let parsed = parse_litellm_prices_capped(&bytes, 2);
        assert!(parsed.capped, "the table filled before the file ended");
        assert_eq!(parsed.table.len(), 2);
        // A file that fits is not capped.
        let fits = parse_litellm_prices_capped(&bytes, 4);
        assert!(!fits.capped);
        assert_eq!(fits.table.len(), 4);
    }

    /// The stored form round-trips through JSON (it travels through `kv`).
    #[test]
    fn stored_prices_round_trip() {
        let stored = StoredPrices {
            fetched_at: "2026-12-09T04:00:00Z".parse().unwrap(),
            models: table(&[("m", prices(1.0, 2.0))]),
        };
        let value = serde_json::to_value(&stored).unwrap();
        let back: StoredPrices = serde_json::from_value(value).unwrap();
        assert_eq!(back, stored);
    }
}
