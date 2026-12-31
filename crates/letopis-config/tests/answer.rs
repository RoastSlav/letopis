//! The `[answer]` section: the token budget the answer context
//! fills items to, with its default and the validation that guards it.

mod common;

use common::{BASE, env};
use letopis_config::{DEFAULT_ANSWER_CONTEXT_TOKENS, load_str};

/// 1. Without an `[answer]` section the default budget applies: sized for the answer
///    model.
#[test]
fn defaults_without_an_answer_section() {
    let config = load_str(BASE, &env()).unwrap();
    assert_eq!(config.answer.context_tokens, DEFAULT_ANSWER_CONTEXT_TOKENS);
}

/// 2. An explicit `[answer]` section is read: the budget is the configured number.
#[test]
fn an_explicit_answer_section_is_read() {
    let toml_text = format!("{BASE}\n[answer]\ncontext_tokens = 8192\n");
    let config = load_str(&toml_text, &env()).unwrap();
    assert_eq!(config.answer.context_tokens, 8192);
}

/// 3. A budget that is not a positive number of tokens is refused, naming the key:
///    zero would show no knowledge at all, an absurd one would overflow any model.
#[test]
fn an_out_of_range_context_tokens_is_refused() {
    for value in ["0", "500000"] {
        let toml_text = format!("{BASE}\n[answer]\ncontext_tokens = {value}\n");
        let err = load_str(&toml_text, &env()).unwrap_err();
        let message = err.to_string();
        assert!(message.contains("answer.context_tokens"), "{message}");
    }
}

/// 4. An unknown key in `[answer]` is refused (the section names its keys).
#[test]
fn an_unknown_answer_key_is_refused() {
    let toml_text = format!("{BASE}\n[answer]\nmax_items = 15\n");
    let err = load_str(&toml_text, &env()).unwrap_err();
    let message = err.to_string();
    assert!(message.contains("answer"), "{message}");
}
