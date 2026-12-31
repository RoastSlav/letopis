//! The `calculate` tool: one arithmetic expression, computed by a hand-written parser.
//! The answer step must never add prices in its head (models get totals
//! wrong), so every sum, difference or total goes
//! through here. No new crate: the grammar is small — numbers with decimals, `+ - * /`,
//! parentheses and unary minus.

use super::{Tool, ToolCtx, string_arg};
use async_trait::async_trait;
use serde_json::Value;

/// The longest expression the tool takes: a total is a handful of prices, and a
/// longer string is a mistake or an attempt to make the parser work hard (rule R13).
const EXPR_CAP: usize = 200;

/// Computes one arithmetic expression: `calculate {"expression": "99.90+399+18.28"}`.
/// The result carries two decimals; bad input and division by zero are messages for the
/// model, never a panic.
#[derive(Debug, Default)]
pub struct Calculate;

#[async_trait]
impl Tool for Calculate {
    fn name(&self) -> &str {
        "calculate"
    }

    fn describe(&self) -> &str {
        "calculate {\"expression\": \"99.90+399+18.28\"} — compute one arithmetic \
         expression (decimals, + - * /, parentheses, unary minus); every sum, difference \
         or total goes through it, never added in your head"
    }

    async fn call(&self, args: &Value, _ctx: &ToolCtx) -> Result<String, String> {
        let expression = string_arg(args, "expression")?;
        evaluate(&expression).map(|value| format!("{value:.2}"))
    }
}

/// One expression, evaluated and rounded to two decimals. Shared with the tests in
/// [`crate::tools::tests`].
///
/// # Errors
///
/// A message for the model: an empty or too long expression, a character that is not
/// part of the grammar, a number that does not parse, an unclosed parenthesis, a
/// leftover tail, division by zero, or a result that is not finite.
pub(super) fn evaluate(expression: &str) -> Result<f64, String> {
    let trimmed = expression.trim();
    if trimmed.is_empty() {
        return Err("the expression is empty".to_string());
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() > EXPR_CAP {
        return Err(format!(
            "the expression is longer than {EXPR_CAP} characters"
        ));
    }
    let mut parser = Parser {
        chars: &chars,
        at: 0,
    };
    let value = parser.expression()?;
    parser.skip_spaces();
    if parser.at < chars.len() {
        let rest: String = chars[parser.at..].iter().collect();
        return Err(format!(
            "the expression does not end: \"{rest}\" is left over"
        ));
    }
    let rounded = (value * 100.0).round() / 100.0;
    if !rounded.is_finite() {
        return Err("the result is not a finite number".to_string());
    }
    // A rounded zero keeps its sign otherwise: `-0.00` reads as a mistake.
    Ok(if rounded == 0.0 { 0.0 } else { rounded })
}

/// A recursive-descent parser over one expression's characters: `expression` is the
/// lowest precedence (`+ -`), then `term` (`* /`), then `factor` (unary signs) and
/// `primary` (a number or a parenthesised expression).
struct Parser<'a> {
    chars: &'a [char],
    /// The character being looked at.
    at: usize,
}

impl Parser<'_> {
    /// Steps over spaces; the grammar allows them between anything.
    fn skip_spaces(&mut self) {
        while self.at < self.chars.len() && self.chars[self.at].is_whitespace() {
            self.at += 1;
        }
    }

    /// Eats the next character when it is `c` (spaces skipped first); `false` when it
    /// is not, and the position does not move.
    fn eat(&mut self, c: char) -> bool {
        self.skip_spaces();
        if self.chars.get(self.at) == Some(&c) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    /// `term (('*' | '/') term)*`, left to right. Division by zero is a message, not
    /// an infinity the model would have to notice.
    fn term(&mut self) -> Result<f64, String> {
        let mut value = self.factor()?;
        loop {
            if self.eat('*') {
                value *= self.factor()?;
            } else if self.eat('/') {
                let divisor = self.factor()?;
                if divisor == 0.0 {
                    return Err("division by zero".to_string());
                }
                value /= divisor;
            } else {
                return Ok(value);
            }
        }
    }

    /// `term (('+' | '-') term)*`, left to right.
    fn expression(&mut self) -> Result<f64, String> {
        let mut value = self.term()?;
        loop {
            if self.eat('+') {
                value += self.term()?;
            } else if self.eat('-') {
                value -= self.term()?;
            } else {
                return Ok(value);
            }
        }
    }

    /// `('+' | '-')* primary`: the unary signs, applied to what follows.
    fn factor(&mut self) -> Result<f64, String> {
        let mut negative = false;
        loop {
            if self.eat('-') {
                negative = !negative;
            } else if self.eat('+') {
                // A leading plus changes nothing.
            } else {
                break;
            }
        }
        let value = self.primary()?;
        Ok(if negative { -value } else { value })
    }

    /// A number or a parenthesised expression.
    fn primary(&mut self) -> Result<f64, String> {
        self.skip_spaces();
        match self.chars.get(self.at) {
            Some('(') => {
                self.at += 1;
                let value = self.expression()?;
                if !self.eat(')') {
                    return Err("a parenthesis is not closed".to_string());
                }
                Ok(value)
            }
            Some(&c) if c.is_ascii_digit() || c == '.' => self.number(),
            Some(&c) => Err(format!("\"{c}\" is not part of an arithmetic expression")),
            None => Err("the expression ends early".to_string()),
        }
    }

    /// One number: digits with at most one dot. Anything else the scan stops at is
    /// the caller's problem (`"1e3"`, `"1.2.3"`).
    fn number(&mut self) -> Result<f64, String> {
        let start = self.at;
        while self.at < self.chars.len()
            && (self.chars[self.at].is_ascii_digit() || self.chars[self.at] == '.')
        {
            self.at += 1;
        }
        let text: String = self.chars[start..self.at].iter().collect();
        text.parse::<f64>()
            .map_err(|_| format!("\"{text}\" is not a number"))
    }
}
