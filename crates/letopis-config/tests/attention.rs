//! The `[attention]` section: the daily asking budget's three numbers,
//! with their defaults.

mod common;

use common::{BASE, env};
use letopis_config::{
    DEFAULT_ATTENTION_DAILY_TOTAL, DEFAULT_ATTENTION_PROPOSAL_MAX, DEFAULT_ATTENTION_REVIEW_MAX,
    load_str,
};

/// 1. Without an `[attention]` section the defaults apply: 8 a day,
///    proposals at most 3, review at most 5.
#[test]
fn defaults_without_an_attention_section() {
    let config = load_str(BASE, &env()).unwrap();
    assert_eq!(config.attention.daily_total, DEFAULT_ATTENTION_DAILY_TOTAL);
    assert_eq!(
        config.attention.proposal_max,
        DEFAULT_ATTENTION_PROPOSAL_MAX
    );
    assert_eq!(config.attention.review_max, DEFAULT_ATTENTION_REVIEW_MAX);
}

/// 2. An explicit `[attention]` section is read, key by key.
#[test]
fn an_explicit_attention_section_is_read() {
    let toml_text =
        format!("{BASE}\n[attention]\ndaily_total = 6\nproposal_max = 2\nreview_max = 4\n");
    let config = load_str(&toml_text, &env()).unwrap();
    assert_eq!(config.attention.daily_total, 6);
    assert_eq!(config.attention.proposal_max, 2);
    assert_eq!(config.attention.review_max, 4);
}

/// 3. A part of the section is read on its own; the rest keeps
///    its default.
#[test]
fn a_partial_attention_section_keeps_the_other_defaults() {
    let toml_text = format!("{BASE}\n[attention]\ndaily_total = 10\n");
    let config = load_str(&toml_text, &env()).unwrap();
    assert_eq!(config.attention.daily_total, 10);
    assert_eq!(
        config.attention.proposal_max,
        DEFAULT_ATTENTION_PROPOSAL_MAX
    );
    assert_eq!(config.attention.review_max, DEFAULT_ATTENTION_REVIEW_MAX);
}

/// 4. An unknown key in `[attention]` is refused (the section names its keys).
#[test]
fn an_unknown_attention_key_is_refused() {
    let toml_text = format!("{BASE}\n[attention]\nweekly_total = 40\n");
    let err = load_str(&toml_text, &env()).unwrap_err();
    let message = err.to_string();
    assert!(message.contains("attention"), "{message}");
}

/// 5. Every number is a count of cards: at least one each, and the review's
///    share is bounded by the review's own bound — five.
#[test]
fn an_out_of_range_attention_number_is_refused() {
    for (key, value) in [
        ("daily_total", "0"),
        ("proposal_max", "0"),
        ("review_max", "0"),
        ("review_max", "6"),
    ] {
        let toml_text = format!("{BASE}\n[attention]\n{key} = {value}\n");
        let err = load_str(&toml_text, &env()).unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains(&format!("attention.{key}")),
            "{key} = {value}: {message}"
        );
    }
}
