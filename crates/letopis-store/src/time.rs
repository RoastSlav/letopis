//! Time at the database boundary: sqlx has no `jiff` support, so timestamps and dates
//! travel as `chrono` types. Postgres stores timestamps with microsecond precision.

use chrono::Datelike;
use chrono::Timelike;
use letopis_core::error::StoreError;

use crate::error::backend;

/// A `jiff` timestamp as a `chrono` one for the database.
///
/// `jiff` keeps nanoseconds; Postgres stores microseconds, so anything finer is truncated.
pub(crate) fn to_db(t: jiff::Timestamp) -> chrono::DateTime<chrono::Utc> {
    // Every jiff timestamp (years -9999..=9999) is inside chrono's range, so the
    // conversion cannot fail.
    chrono::DateTime::from_timestamp_micros(t.as_microsecond()).unwrap_or_default()
}

/// A database timestamp back to `jiff`.
pub(crate) fn from_db(t: chrono::DateTime<chrono::Utc>) -> Result<jiff::Timestamp, StoreError> {
    // Postgres only ever gives microseconds.
    let micros = t.timestamp_micros();
    jiff::Timestamp::from_nanosecond(i128::from(micros) * 1_000).map_err(backend)
}

/// A timestamp as the database stores it: truncated to microseconds, so a time handed back
/// without a reload equals the one read back.
pub(crate) fn truncate(t: jiff::Timestamp) -> Result<jiff::Timestamp, StoreError> {
    from_db(to_db(t))
}

// The items store uses the date pair below.

/// A `jiff` date as a `chrono` one for the database.
pub(crate) fn to_db_date(d: jiff::civil::Date) -> chrono::NaiveDate {
    // jiff dates are valid calendar dates inside chrono's range; month and day
    // are always 1..=12 and 1..=31.
    chrono::NaiveDate::from_ymd_opt(i32::from(d.year()), d.month() as u32, d.day() as u32)
        .unwrap_or_default()
}

/// A database date back to `jiff`.
pub(crate) fn from_db_date(d: chrono::NaiveDate) -> Result<jiff::civil::Date, StoreError> {
    jiff::civil::Date::new(
        i16::try_from(d.year()).map_err(backend)?,
        i8::try_from(d.month()).map_err(backend)?,
        i8::try_from(d.day()).map_err(backend)?,
    )
    .map_err(backend)
}

/// A `jiff` time of day as a `chrono` one for the database.
pub(crate) fn to_db_time(t: jiff::civil::Time) -> chrono::NaiveTime {
    chrono::NaiveTime::from_hms_nano_opt(
        u32::try_from(t.hour()).unwrap_or(0),
        u32::try_from(t.minute()).unwrap_or(0),
        u32::try_from(t.second()).unwrap_or(0),
        u32::try_from(t.subsec_nanosecond()).unwrap_or(0),
    )
    .unwrap_or_default()
}

/// A database time back to `jiff`. Postgres keeps microseconds.
pub(crate) fn from_db_time(t: chrono::NaiveTime) -> Result<jiff::civil::Time, StoreError> {
    let micros = t.nanosecond() / 1_000 * 1_000;
    jiff::civil::Time::new(
        i8::try_from(t.hour()).map_err(backend)?,
        i8::try_from(t.minute()).map_err(backend)?,
        i8::try_from(t.second()).map_err(backend)?,
        i32::try_from(micros).map_err(backend)?,
    )
    .map_err(backend)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_round_trip() {
        for (second, nanosecond) in [
            (1_800_000_000, 0),
            (1_800_000_000, 123_456_789),
            (-5, -123_456_789),
        ] {
            let ts = jiff::Timestamp::new(second, nanosecond).unwrap();
            // Postgres keeps microseconds; the rest is truncated away.
            let micros = ts.as_microsecond();
            let expected =
                jiff::Timestamp::new(micros / 1_000_000, ((micros % 1_000_000) * 1_000) as i32)
                    .unwrap();
            assert_eq!(from_db(to_db(ts)).unwrap(), expected);
        }
    }

    #[test]
    fn date_round_trip() {
        let d = jiff::civil::Date::new(2026, 12, 8).unwrap();
        assert_eq!(from_db_date(to_db_date(d)).unwrap(), d);
    }

    /// A time of day round-trips; Postgres keeps microseconds, so a finer
    /// fraction is dropped.
    #[test]
    fn time_round_trip() {
        for nanos in [0, 500_000_000, 123_456_000] {
            let t = jiff::civil::Time::new(10, 30, 15, nanos).unwrap();
            let kept = nanos / 1_000 * 1_000;
            assert_eq!(
                from_db_time(to_db_time(t)).unwrap(),
                jiff::civil::Time::new(10, 30, 15, kept).unwrap()
            );
        }
    }
}
