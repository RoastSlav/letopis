//! The `calculate` tests: the grammar (precedence, parentheses, decimals, unary
//! minus), the errors (division by zero, garbage) and the tool over the JSON the model
//! sends.

use super::ctx;
use crate::tools::calculate::evaluate;
use crate::tools::{Calculate, Tool};
use letopis_core::error::FetchError;
use serde_json::json;

/// The value of one expression, for the arithmetic tests.
fn of(expression: &str) -> Result<f64, String> {
    evaluate(expression)
}

/// Precedence: multiplication before addition.
#[test]
fn multiplication_comes_before_addition() {
    assert_eq!(of("2+3*4").unwrap(), 14.0);
    assert_eq!(of("2*3+4").unwrap(), 10.0);
}

/// Parentheses group, and nest.
#[test]
fn parentheses_group() {
    assert_eq!(of("(2+3)*4").unwrap(), 20.0);
    assert_eq!(of("((1+2)*(3+4))").unwrap(), 21.0);
}

/// The user's total: four prices added exactly (the model summed them wrong).
#[test]
fn decimals_add_exactly() {
    assert_eq!(of("99.90+399+18.28+27.67").unwrap(), 544.85);
}

/// A unary minus, on a number, on a group, and doubled.
#[test]
fn a_unary_minus_applies() {
    assert_eq!(of("-5+2").unwrap(), -3.0);
    assert_eq!(of("-(3+4)*2").unwrap(), -14.0);
    assert_eq!(of("2*-3").unwrap(), -6.0);
    assert_eq!(of("--2").unwrap(), 2.0);
}

/// Within one precedence level, left to right: `8-3-2` is 3, not 7, and `8/4/2`
/// is 1, not 16.
#[test]
fn one_level_runs_left_to_right() {
    assert_eq!(of("8-3-2").unwrap(), 3.0);
    assert_eq!(of("8/4/2").unwrap(), 1.0);
}

/// Division by zero is a message for the model, never an infinity.
#[test]
fn division_by_zero_is_an_error() {
    assert_eq!(of("10/0"), Err("division by zero".to_string()));
    assert_eq!(of("5/(2-2)"), Err("division by zero".to_string()));
}

/// Garbage is a message, never a panic and never a wrong number.
#[test]
fn garbage_is_an_error() {
    assert!(of("1 +").is_err());
    assert!(of("(1+2").is_err());
    assert!(of("abc").is_err());
    assert!(of("1 2").is_err());
    assert!(of("1e3").is_err());
    assert!(of("").is_err());
    assert!(of("   ").is_err());
    assert!(of("1/0 + x").is_err());
}

/// The result carries two decimals, and a rounded zero never reads `-0.00`.
#[test]
fn the_result_carries_two_decimals() {
    assert_eq!(format!("{:.2}", of("2+3*4").unwrap()), "14.00");
    assert_eq!(format!("{:.2}", of("1/3").unwrap()), "0.33");
    assert_eq!(format!("{:.2}", of("-0.001+0.001").unwrap()), "0.00");
}

/// The tool over the JSON the model sends: the total, the errors and a missing argument.
#[tokio::test]
async fn the_tool_computes_and_answers_errors() {
    let c = ctx(Err(FetchError::NotFound));

    let out = Calculate
        .call(&json!({"expression": "99.90+399+18.28+27.67"}), &c)
        .await
        .unwrap();

    assert_eq!(out, "544.85");
    assert_eq!(
        Calculate.call(&json!({"expression": "1/0"}), &c).await,
        Err("division by zero".to_string())
    );
    assert!(Calculate.call(&json!({}), &c).await.is_err());
    assert!(
        Calculate
            .call(&json!({"expression": ""}), &c)
            .await
            .is_err()
    );
}
