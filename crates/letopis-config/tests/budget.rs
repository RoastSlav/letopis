//! The `[budget]` section: the soft number, the opt-in hard cap and
//! the background reserve, with their defaults and the validation that guards them.

mod common;

use common::{BASE, env};
use letopis_config::{DEFAULT_BACKGROUND_RESERVE, DEFAULT_MONTHLY_USD, load_str};

/// 1. Without a `[budget]` section the defaults apply:
///    no hard cap, a $20 soft number and a 0.2 background reserve.
#[test]
fn defaults_without_a_budget_section() {
    let config = load_str(BASE, &env()).unwrap();
    assert_eq!(config.budget.monthly_usd, DEFAULT_MONTHLY_USD);
    assert!(!config.budget.hard_cap, "no hard cap by default");
    assert_eq!(config.budget.background_reserve, DEFAULT_BACKGROUND_RESERVE);
}

/// 2. An explicit `[budget]` section is read, key by key: the opt-in hard cap, a
///    custom soft number and a custom reserve.
#[test]
fn an_explicit_budget_section_is_read() {
    let toml_text = format!(
        "{BASE}\n[budget]\nmonthly_usd = 35.5\nhard_cap = true\nbackground_reserve = 0.1\n"
    );
    let config = load_str(&toml_text, &env()).unwrap();
    assert_eq!(config.budget.monthly_usd, 35.5);
    assert!(config.budget.hard_cap);
    assert_eq!(config.budget.background_reserve, 0.1);
}

/// 3. A soft number that is not a finite, positive amount is refused, naming the key.
#[test]
fn a_non_positive_monthly_usd_is_refused() {
    for value in ["0.0", "-5.0"] {
        let toml_text = format!("{BASE}\n[budget]\nmonthly_usd = {value}\n");
        let err = load_str(&toml_text, &env()).unwrap_err();
        let message = err.to_string();
        assert!(message.contains("budget.monthly_usd"), "{message}");
    }
}

/// 4. A background reserve outside 0..=1 is refused, naming the key.
#[test]
fn an_out_of_range_background_reserve_is_refused() {
    for value in ["-0.1", "1.5"] {
        let toml_text = format!("{BASE}\n[budget]\nbackground_reserve = {value}\n");
        let err = load_str(&toml_text, &env()).unwrap_err();
        let message = err.to_string();
        assert!(message.contains("budget.background_reserve"), "{message}");
    }
}

/// 5. An unknown key in `[budget]` is refused (the section names its keys).
#[test]
fn an_unknown_budget_key_is_refused() {
    let toml_text = format!("{BASE}\n[budget]\nwarn_at = 0.8\n");
    let err = load_str(&toml_text, &env()).unwrap_err();
    let message = err.to_string();
    assert!(message.contains("budget"), "{message}");
}
