//! Splitting long text into messages that fit the platform's limit.

/// Discord's message limit in characters, with room for links and formatting.
pub const LIMIT: usize = 1900;

/// Splits `text` into parts of at most `limit` characters, cutting at line breaks
/// when one is in reach and hard-cutting when there is none. Empty input gives no
/// parts.
///
/// Parts keep the text in order; the line breaks the cuts happen on are dropped,
/// Counting is by characters, not bytes,
/// so multi-byte text stays intact.
pub fn split_text(text: &str, limit: usize) -> Vec<String> {
    split_by(text, limit, |_| 1)
}

/// Like [`split_text`], but `limit` counts UTF-16 code units, the way Telegram measures a
/// message: an astral character (most emoji) counts 2, and a cut never falls inside one.
pub fn split_text_utf16(text: &str, limit: usize) -> Vec<String> {
    split_by(text, limit, char::len_utf16)
}

/// The shared splitter: `width` is what one character counts against `limit`.
fn split_by(text: &str, limit: usize, width: fn(char) -> usize) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        // The byte length of the longest prefix that fits (always one character at least).
        let mut used = 0;
        let mut fit = rest.len();
        for (i, c) in rest.char_indices() {
            used += width(c);
            if used > limit && i > 0 {
                fit = i;
                break;
            }
        }
        if fit == rest.len() {
            parts.push(rest.to_string());
            break;
        }
        // The last line break within the prefix; a break at position 0 would make no
        // progress, so it does not count.
        let head = &rest[..fit];
        let cut = head.rfind('\n').filter(|i| *i > 0).unwrap_or(head.len());
        let (head, tail) = rest.split_at(cut);
        parts.push(head.to_string());
        rest = tail.trim_start_matches('\n');
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Short text stays one part, untouched.
    #[test]
    fn short_text_is_one_part() {
        assert_eq!(split_text("hello", 1900), vec!["hello".to_string()]);
        assert!(split_text("", 1900).is_empty(), "empty text has no parts");
    }

    /// A 4000-character text with a line break every 100 characters splits into
    /// three parts, each under the limit, each ending on a line break.
    #[test]
    fn long_text_splits_on_line_breaks() {
        let line = "x".repeat(99) + "\n";
        let text = line.repeat(40); // 4000 chars
        assert_eq!(text.chars().count(), 4000);
        let parts = split_text(&text, 1900);
        assert_eq!(parts.len(), 3, "got {} parts", parts.len());
        for part in &parts {
            assert!(part.chars().count() <= 1900, "part fits the limit");
        }
        // The cuts happen on line breaks and drop them, so rejoining with a
        // break gives the original text back.
        assert_eq!(parts.join("\n"), text);
    }

    /// With no line break anywhere, the split is hard: exactly `limit` chars per
    /// part until the end.
    #[test]
    fn no_line_breaks_hard_split() {
        let text = "a".repeat(4000);
        let parts = split_text(&text, 1900);
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].chars().count(), 1900);
        assert_eq!(parts[1].chars().count(), 1900);
        assert_eq!(parts[2].chars().count(), 200);
    }

    /// Multi-byte characters are counted, not bytes: a limit of 3 keeps 3
    /// characters even when they are six bytes.
    #[test]
    fn counting_is_by_character() {
        let text = "апр".repeat(10); // Cyrillic, two bytes each
        let parts = split_text(&text, 3);
        assert!(parts.iter().all(|p| p.chars().count() <= 3));
        assert_eq!(
            parts
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(""),
            text
        );
    }

    /// Telegram counts UTF-16 units: 3000 astral emoji (2 units each) cannot sit in one
    /// 4096-unit part, no part is over the limit, and no emoji is cut in two.
    #[test]
    fn utf16_counting_keeps_astral_characters_whole() {
        let text = "\u{1F600}".repeat(3000);
        let parts = split_text_utf16(&text, 4096);
        assert_eq!(parts.len(), 2);
        for part in &parts {
            assert!(part.encode_utf16().count() <= 4096, "part fits in units");
            assert!(part.chars().all(|c| c == '\u{1F600}'), "no emoji is cut");
        }
        assert_eq!(parts.concat(), text);
        // The char-counting splitter would have let 4096 emoji (8192 units) through.
        assert_eq!(split_text(&text, 4096).len(), 1);
    }
}
