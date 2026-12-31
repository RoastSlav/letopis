//! Parsing the config file's text. A TOML error's `Display` quotes the source line, which may
//! hold a literal token, so the message here is the parser's own words plus the line
//! and column, never the text.

use toml::Table;

use crate::ConfigError;

/// Parses `text` as a TOML table; a failure names the line and column, not the source.
///
/// # Errors
///
/// [`ConfigError::Invalid`] (path `<file>`) when the text is not TOML.
pub(crate) fn parse_table(text: &str) -> Result<Table, ConfigError> {
    toml::from_str(text).map_err(|err| {
        let place = err
            .span()
            .map(|span| {
                let before = &text[..span.start.min(text.len())];
                let line = before.matches('\n').count() + 1;
                let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
                format!(" at line {line}, column {column}")
            })
            .unwrap_or_default();
        ConfigError::Invalid {
            path: "<file>".to_string(),
            message: format!("{}{place}", err.message()),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_parse_error_names_the_place_and_never_the_source() {
        let text = "[discord]\ntoken = sk-live-SECRET123 oops\n";
        let message = parse_table(text).unwrap_err().to_string();
        assert!(message.contains("line 2"), "{message}");
        assert!(!message.contains("SECRET123"), "{message}");
        assert!(!message.contains("sk-live"), "{message}");
    }

    #[test]
    fn good_text_parses() {
        assert!(parse_table("a = 1\n").unwrap().contains_key("a"));
    }
}
