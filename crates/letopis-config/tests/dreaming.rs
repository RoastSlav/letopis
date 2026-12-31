//! The `[dreaming]` section: defaults, explicit values, and the deprecated
//! `[schedule] tidy` key as a fallback for the quiet start. The deprecation warning's
//! capture lives in `dreaming_warning.rs` (one test per process, see there).

mod common;

use common::{BASE, env};
use jiff::civil::Time;
use letopis_config::load_str;

/// 1. Without a `[dreaming]` section the user's defaults apply: the quiet
///    window is 01:00–06:00, enabled, 20 calls, 60 minutes.
#[test]
fn defaults_without_a_dreaming_section() {
    let config = load_str(BASE, &env()).unwrap();
    let dreaming = &config.dreaming;
    assert_eq!(dreaming.quiet_start, Time::new(1, 0, 0, 0).unwrap());
    assert_eq!(dreaming.quiet_end, Time::new(6, 0, 0, 0).unwrap());
    assert!(dreaming.enabled);
    assert_eq!(dreaming.max_model_calls, 20);
    assert_eq!(dreaming.max_minutes, 60);
}

/// 2. An explicit `[dreaming]` section is read, key by key.
#[test]
fn an_explicit_dreaming_section_is_read() {
    let toml_text = format!(
        "{BASE}\n[dreaming]\nquiet_start = \"02:30\"\nquiet_end = \"05:00\"\n\
         enabled = false\nmax_model_calls = 5\nmax_minutes = 30\n"
    );
    let config = load_str(&toml_text, &env()).unwrap();
    let dreaming = &config.dreaming;
    assert_eq!(dreaming.quiet_start, Time::new(2, 30, 0, 0).unwrap());
    assert_eq!(dreaming.quiet_end, Time::new(5, 0, 0, 0).unwrap());
    assert!(!dreaming.enabled);
    assert_eq!(dreaming.max_model_calls, 5);
    assert_eq!(dreaming.max_minutes, 30);
}

/// 3. The old `[schedule] tidy` key still parses: it becomes the
///    quiet start. The deprecation warning it fires is asserted in `dreaming_warning.rs`
///    (that test runs alone in its own binary: capturing tracing events next to tests
///    that fire bare warns is flaky).
#[test]
fn the_old_tidy_key_falls_back_to_quiet_start() {
    let toml_text = BASE.replace(
        "evening_review = \"19:00\"",
        "evening_review = \"19:00\"\ntidy = \"04:00\"",
    );
    let config = load_str(&toml_text, &env()).unwrap();
    assert_eq!(config.dreaming.quiet_start, Time::new(4, 0, 0, 0).unwrap());
    // Everything else keeps its default.
    assert_eq!(config.dreaming.quiet_end, Time::new(6, 0, 0, 0).unwrap());
}

/// 4. `[dreaming] quiet_start` wins over the old key when both are there.
#[test]
fn dreaming_quiet_start_wins_over_the_old_key() {
    let with_tidy = BASE.replace(
        "evening_review = \"19:00\"",
        "evening_review = \"19:00\"\ntidy = \"04:00\"",
    );
    let toml_text = format!("{with_tidy}\n[dreaming]\nquiet_start = \"01:30\"\n");
    let config = load_str(&toml_text, &env()).unwrap();
    assert_eq!(config.dreaming.quiet_start, Time::new(1, 30, 0, 0).unwrap());
}

/// 5. `max_minutes` is capped at 240: the dream lane's handler timeout
///    follows the budget, and a typo must not wedge the lane.
#[test]
fn max_minutes_is_capped_at_240() {
    let at_cap = format!("{BASE}\n[dreaming]\nmax_minutes = 240\n");
    assert!(
        load_str(&at_cap, &env()).is_ok(),
        "240 minutes is within the cap"
    );
    let over = format!("{BASE}\n[dreaming]\nmax_minutes = 241\n");
    let err = load_str(&over, &env()).unwrap_err();
    assert!(
        err.to_string().contains("dreaming.max_minutes"),
        "the error names the path: {err}"
    );
}

/// 6. The quiet window must not be empty and the budgets must be positive:
///    `quiet_start != quiet_end`, `max_minutes > 0`, `max_model_calls > 0`.
#[test]
fn the_quiet_window_and_budgets_are_validated() {
    let same = format!("{BASE}\n[dreaming]\nquiet_start = \"05:00\"\nquiet_end = \"05:00\"\n");
    let err = load_str(&same, &env()).unwrap_err();
    assert!(
        err.to_string().contains("dreaming.quiet_start"),
        "the error names the path: {err}"
    );

    let zero_minutes = format!("{BASE}\n[dreaming]\nmax_minutes = 0\n");
    let err = load_str(&zero_minutes, &env()).unwrap_err();
    assert!(
        err.to_string().contains("dreaming.max_minutes"),
        "the error names the path: {err}"
    );

    let zero_calls = format!("{BASE}\n[dreaming]\nmax_model_calls = 0\n");
    let err = load_str(&zero_calls, &env()).unwrap_err();
    assert!(
        err.to_string().contains("dreaming.max_model_calls"),
        "the error names the path: {err}"
    );

    // A midnight-crossing window (quiet_end before quiet_start) is valid: it ends the
    // next day.
    let crossing = format!("{BASE}\n[dreaming]\nquiet_start = \"23:00\"\nquiet_end = \"06:00\"\n");
    assert!(
        load_str(&crossing, &env()).is_ok(),
        "a window that crosses midnight is a valid config"
    );
}
