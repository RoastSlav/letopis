//! One small layout for the chat messages (receipts, checks, cards, the morning).
//! Discord renders Markdown; these helpers build the few pieces every surface uses:
//! bold titles, quoted text and small status lines. The CLI prints the same text.

use crate::text::cut_at_word_boundary;

/// `text` with Markdown's special characters (`\ * _ ~ | > #` and the backtick) escaped
/// by a backslash, so it renders literally.
#[must_use]
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '*' | '_' | '~' | '|' | '>' | '#' | '`') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A title in bold, escaped: `**Home Furnishing**`.
#[must_use]
pub fn bold(title: &str) -> String {
    format!("**{}**", escape(title))
}

/// `text` as a quote block: cut at a word boundary with `…` when it is over `cap`
/// characters, then every line prefixed with `> `.
#[must_use]
pub fn quote(text: &str, cap: usize) -> String {
    let text = text.trim();
    let cut = if text.chars().count() > cap {
        let head = cut_at_word_boundary(text, cap)
            .unwrap_or_else(|| text.chars().take(cap).collect::<String>());
        format!("{head}…")
    } else {
        text.to_string()
    };
    cut.lines()
        .map(|line| format!("> {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A small-text line: `-# <line>`.
#[must_use]
pub fn small(line: &str) -> String {
    format!("-# {line}")
}

#[cfg(test)]
mod tests {
    use super::{bold, escape, quote, small};

    #[test]
    fn a_title_with_markdown_characters_renders_literally_in_bold() {
        assert_eq!(bold("a*b_c"), "**a\\*b\\_c**");
        assert_eq!(escape("`x` ~ | > # \\"), "\\`x\\` \\~ \\| \\> \\# \\\\");
    }

    #[test]
    fn a_quote_is_cut_at_a_space_and_ends_with_an_ellipsis() {
        let q = quote("one two three four", 10);
        assert_eq!(q, "> one two…");
    }

    #[test]
    fn a_cut_quote_keeps_a_word_that_fits_and_handles_cyrillic() {
        assert_eq!(quote("one two three", 7), "> one two…");
        assert_eq!(
            quote("Трябва да махна предния бюфет", 25),
            "> Трябва да махна предния…"
        );
    }

    #[test]
    fn a_short_quote_is_not_cut_and_every_line_is_prefixed() {
        assert_eq!(quote("a b\nc d", 100), "> a b\n> c d");
    }

    #[test]
    fn small_prefixes_the_marker() {
        assert_eq!(small("x"), "-# x");
    }
}
