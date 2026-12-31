//! Filing dates as structured shapes: the model never copies a phrase — it
//! writes what the date *means* as JSON (`{"in": {"days": 1}}`, `{"end_of": "week",
//! "offset": 1}`, `{"weekday": 5}`, `{"month": 3, "day": 12}`, …), and the code does
//! the calendar math against the capture's own time in the user's zone.
//! A coarse span dates the whole period: the week ends on its Sunday,
//! the month on its last day, the year on December 31. "After a year or two" is
//! `{"in": {"years": 1}}` with the model's own `"waiting_on": "time"` — the due is the
//! check date; the code never guesses a vague year from words. Any other value (a
//! phrase string, an unknown key, an out-of-range number) is invalid at the parse
//! boundary (R13: one repair attempt), never guessed.

mod parse;
mod resolve;

pub use resolve::resolve;

use jiff::Span;
use jiff::civil::Date;
use serde::de;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

/// The largest offset an `in` shape may ask for, in days: about ten years. Every
/// offset is bounded by its unit's equivalent of [`MAX_DAYS`].
const MAX_DAYS: i64 = 3650;
/// [`MAX_DAYS`] days in weeks.
pub(super) const MAX_WEEKS: i64 = 521;
/// [`MAX_DAYS`] days in months.
const MAX_MONTHS: i64 = 120;
/// [`MAX_DAYS`] days in years.
const MAX_YEARS: i64 = 10;

/// The unit of an `{"in": {...}}` offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OffsetUnit {
    /// Days.
    Days,
    /// Weeks.
    Weeks,
    /// Months — clamped to the month's end when the day does not exist.
    Months,
    /// Years.
    Years,
}

impl OffsetUnit {
    /// The JSON key this unit is written under.
    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Days => "days",
            Self::Weeks => "weeks",
            Self::Months => "months",
            Self::Years => "years",
        }
    }

    /// The largest offset this unit allows — [`MAX_DAYS`] days' worth.
    pub(super) fn max(self) -> i64 {
        match self {
            Self::Days => MAX_DAYS,
            Self::Weeks => MAX_WEEKS,
            Self::Months => MAX_MONTHS,
            Self::Years => MAX_YEARS,
        }
    }

    /// The span of `n` units: months and years clamp to the period's end (jiff).
    pub(super) fn span(self, n: i64) -> Span {
        match self {
            Self::Days => Span::new().days(n),
            Self::Weeks => Span::new().weeks(n),
            Self::Months => Span::new().months(n),
            Self::Years => Span::new().years(n),
        }
    }
}

/// The period an `{"end_of": ...}` names: its end dates the whole span.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Period {
    /// The week — its end is Sunday.
    Week,
    /// The month — its end is the last day.
    Month,
    /// The year — its end is December 31.
    Year,
}

impl Period {
    /// The JSON key this period is written under.
    fn key(self) -> &'static str {
        match self {
            Self::Week => "week",
            Self::Month => "month",
            Self::Year => "year",
        }
    }

    /// The largest offset this period allows — [`MAX_DAYS`] days' worth.
    pub(super) fn max(self) -> i64 {
        match self {
            Self::Week => MAX_WEEKS,
            Self::Month => MAX_MONTHS,
            Self::Year => MAX_YEARS,
        }
    }
}

/// A due date as the model reads it: an exact date the user gave, or one
/// structured meaning relative to the capture's own time. [`resolve`] lands every
/// shape on a date; anything else is refused at the parse boundary (R13).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    /// `"2026-12-12"` — an exact date the user gave.
    Date(Date),
    /// `{"in": {"days": n}}` (or `weeks`, `months`, `years`) — the capture's time plus
    /// an offset; `n` may be negative for a past event, `|n|` bounded by
    /// [`MAX_DAYS`] days' worth.
    In {
        /// What the offset counts in.
        unit: OffsetUnit,
        /// How many of them, negative for a past event.
        n: i64,
    },
    /// `{"end_of": "week"}` (`month`, `year`), optional `"offset": n` (default 0) —
    /// the end of this (0) or a later (1, 2…) period: Sunday, the last day of the
    /// month, December 31.
    EndOf {
        /// Which period's end.
        period: Period,
        /// How many periods forward, 0 for this one.
        offset: i64,
    },
    /// `{"weekday": 1..=7}` (ISO, Monday = 1), optional `"offset": n` (default 0) —
    /// the next such weekday, never today; the offset adds weeks.
    Weekday {
        /// The weekday, ISO (Monday = 1 … Sunday = 7).
        day: u8,
        /// How many weeks to add, 0 for the next occurrence.
        offset: i64,
    },
    /// `{"month": 1..=12}`, optional `"day": 1..=31`, optional `"year": YYYY` —
    /// the next occurrence on or after the capture's day: that day (a day the month
    /// does not have falls to its last day), else the month's last day; next year when
    /// it has passed. When `year` is given, that year is used as-is (never replaced by
    /// "next occurrence" math).
    Month {
        /// The month, 1 = January.
        month: u8,
        /// The day within it, or `None` for the month's last day.
        day: Option<u8>,
        /// The year when the message names one; `None` means the next occurrence.
        year: Option<i16>,
    },
}

impl Due {
    /// The canonical JSON this shape writes back as: the input shape, defaults filled.
    fn json(&self) -> Value {
        match self {
            Due::Date(date) => Value::String(date.to_string()),
            Due::In { unit, n } => {
                let inner = Map::from_iter([(unit.key().to_string(), Value::from(*n))]);
                Value::Object(Map::from_iter([("in".to_string(), Value::Object(inner))]))
            }
            Due::EndOf { period, offset } => {
                let mut map = Map::from_iter([(
                    "end_of".to_string(),
                    Value::String(period.key().to_string()),
                )]);
                with_offset(&mut map, *offset);
                Value::Object(map)
            }
            Due::Weekday { day, offset } => {
                let mut map =
                    Map::from_iter([("weekday".to_string(), Value::from(i64::from(*day)))]);
                with_offset(&mut map, *offset);
                Value::Object(map)
            }
            Due::Month { month, day, year } => {
                let mut map =
                    Map::from_iter([("month".to_string(), Value::from(i64::from(*month)))]);
                if let Some(day) = day {
                    map.insert("day".to_string(), Value::from(i64::from(*day)));
                }
                if let Some(year) = year {
                    map.insert("year".to_string(), Value::from(i64::from(*year)));
                }
                Value::Object(map)
            }
        }
    }
}

/// Adds `"offset": n` when it is not the default 0.
fn with_offset(map: &mut Map<String, Value>, offset: i64) {
    if offset != 0 {
        map.insert("offset".to_string(), Value::from(offset));
    }
}

impl Serialize for Due {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.json().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Due {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        parse::parse(&value).map_err(de::Error::custom)
    }
}
