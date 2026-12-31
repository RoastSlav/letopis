//! The topic tag: a lowercase slug items carry.

use crate::error::DomainError;
use serde::{Deserialize, Serialize};
use std::fmt;

/// A subject tag: lowercase words joined by `-`, like `home-lab`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Topic(String);

impl Topic {
    /// Normalizes free text into a topic: lowercase, spaces and `_` become `-`, anything other
    /// than letters, digits and `-` is dropped, repeated and edge `-` removed. Fails when nothing
    /// is left or it is longer than 40 characters.
    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        let mut out = String::new();
        for c in raw.trim().chars().flat_map(char::to_lowercase) {
            if c.is_alphanumeric() {
                out.push(c);
            } else if (c == ' ' || c == '-' || c == '_') && !out.ends_with('-') {
                out.push('-');
            }
        }
        let out = out.trim_matches('-').to_string();
        if out.is_empty() {
            return Err(DomainError::invalid(
                "topic",
                format!("{raw:?} has no letters"),
            ));
        }
        if out.chars().count() > 40 {
            return Err(DomainError::invalid(
                "topic",
                format!("{raw:?} is too long"),
            ));
        }
        Ok(Self(out))
    }

    /// The slug.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Topic {
    type Error = DomainError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<Topic> for String {
    fn from(t: Topic) -> Self {
        t.0
    }
}

impl fmt::Display for Topic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topic_normalizes() {
        assert_eq!(Topic::parse(" Home Lab ").unwrap().as_str(), "home-lab");
        assert_eq!(Topic::parse("home_lab--x").unwrap().as_str(), "home-lab-x");
        assert_eq!(Topic::parse("Колата").unwrap().as_str(), "колата");
        assert!(Topic::parse(" -- ").is_err());
    }
}
