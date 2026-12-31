//! Small text helpers the whole engine shares.
//!
//! Cuts are char-safe (R13): they count characters, never bytes.

/// `text` cut to at most `max_chars` characters, char-safely (R13).
pub(crate) fn cut(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

/// `text` cut to at most `cap` characters, char-safely, with an ellipsis when
/// cut (R13).
pub(crate) fn cap_line(text: &str, cap: usize) -> String {
    let taken: String = text.chars().take(cap).collect();
    if text.chars().count() > cap {
        format!("{taken}…")
    } else {
        taken
    }
}

/// Cuts `text` to at most `max_chars` characters, ending at a word boundary. Text that
/// already fits comes back whole; a word that ends exactly at the cap is kept. Returns
/// `None` when there is no word boundary to cut at (so the caller can drop it).
pub(crate) fn cut_at_word_boundary(text: &str, max_chars: usize) -> Option<String> {
    if text.chars().count() <= max_chars {
        return Some(text.to_string());
    }
    let taken: String = text.chars().take(max_chars).collect();
    if text.chars().nth(max_chars).is_some_and(char::is_whitespace) {
        let whole = taken.trim_end();
        return (!whole.is_empty()).then(|| whole.to_string());
    }
    let cut = match taken.rfind(char::is_whitespace) {
        Some(index) if index > 0 => taken[..index].trim_end().to_string(),
        _ => return None,
    };
    if cut.is_empty() { None } else { Some(cut) }
}

/// `"s"` for plural, nothing for one.
pub(crate) fn plural_s<T: PartialEq + From<u8>>(count: T) -> &'static str {
    if count == T::from(1) { "" } else { "s" }
}

/// `word` for one, `words` for many.
pub(crate) fn plural_word(count: usize, word: &str) -> String {
    if count == 1 {
        word.to_string()
    } else {
        format!("{word}s")
    }
}

/// Replace every `[n]` token and every `item n` reference in `text` with the item's
/// title, in quotes. The `item n` form is `item` (the word [`starts_item_word`] finds,
/// any ASCII case) + at least one whitespace + digits. A token whose number `lookup`
/// does not know makes the whole text invalid (`None`): the user must never see a
/// number that does not name an item. A `[` that does not open a `[digits]` token is
/// plain text and stays as it is; so does `item3` (no whitespace between), a number
/// followed by a letter, digit or `_` ("item 3D printer", "item 3я") and a number
/// followed by `.` or `,` + a digit ("item 3.5"). One pass: a title it
/// inserts is never rescanned.
pub(crate) fn resolve_item_refs(
    text: &str,
    lookup: impl Fn(usize) -> Option<String>,
) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '[' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 1 && j < chars.len() && chars[j] == ']' {
                let num: String = chars[i + 1..j].iter().collect();
                let title = num.parse::<usize>().ok().and_then(&lookup)?;
                out.push('"');
                out.push_str(&title);
                out.push('"');
                i = j + 1;
                continue;
            }
            // Not a `[n]` token: the bracket is plain text; keep scanning after it.
            out.push('[');
            i += 1;
            continue;
        }
        if starts_item_word(&chars, i) {
            let mut j = i + 4;
            let mut spaces = 0;
            while j < chars.len() && chars[j].is_whitespace() {
                spaces += 1;
                j += 1;
            }
            let start = j;
            while j < chars.len() && chars[j].is_ascii_digit() {
                j += 1;
            }
            // A number followed by a letter, digit or `_` is part of a word
            // ("item 3D printer"), not a reference — the same `is_alphanumeric`
            // check `starts_item_word` uses on the other side, so a non-ASCII
            // letter ("item 3я") holds it back too. A `.` or `,` right before a
            // digit makes a decimal ("item 3.5"); a sentence-ending "item 3."
            // still resolves.
            let whole_word = match chars.get(j) {
                None => true,
                Some(c) if c.is_alphanumeric() || *c == '_' => false,
                Some('.') | Some(',') => !chars.get(j + 1).is_some_and(char::is_ascii_digit),
                Some(_) => true,
            };
            if spaces > 0 && j > start && whole_word {
                let num: String = chars[start..j].iter().collect();
                let title = num.parse::<usize>().ok().and_then(&lookup)?;
                out.push('"');
                out.push_str(&title);
                out.push('"');
                i = j;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    Some(out)
}

/// Replace `[n]` and `item n` references with the quoted item title when `lookup`
/// knows the number. Unknown references are left unchanged.
pub(crate) fn resolve_numbered_item_refs(
    text: &str,
    lookup: &impl Fn(usize) -> Option<String>,
) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '[' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 1 && j < chars.len() && chars[j] == ']' {
                let num: String = chars[i + 1..j].iter().collect();
                if let Some(title) = num.parse::<usize>().ok().and_then(lookup) {
                    out.push('"');
                    out.push_str(&title);
                    out.push('"');
                    i = j + 1;
                    continue;
                }
            }
        }
        if starts_item_word(&chars, i) {
            let mut j = i + 4;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            let start = j;
            while j < chars.len() && chars[j].is_ascii_digit() {
                j += 1;
            }
            if j > start {
                let num: String = chars[start..j].iter().collect();
                if let Some(title) = num.parse::<usize>().ok().and_then(lookup) {
                    out.push('"');
                    out.push_str(&title);
                    out.push('"');
                    i = j;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Drops `[n]` refs and spaces that trail after the last question mark.
/// Refs inside the sentence stay, so they can still be resolved.
pub(crate) fn strip_refs_after_question(text: &str) -> &str {
    let qpos = text.rfind('?');
    let qpos_full = text.rfind('？');
    let pos = match (qpos, qpos_full) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    let Some(pos) = pos else {
        return text;
    };
    let mut end = pos + 1;
    while end < text.len() && !text.is_char_boundary(end) {
        end += 1;
    }
    let tail = &text[end..];
    let mut rest = tail.trim();
    loop {
        if rest.is_empty() {
            return &text[..end];
        }
        if let Some(after) = rest.strip_prefix('[') {
            let digits_len = after.chars().take_while(|c| c.is_ascii_digit()).count();
            let after_digits = &after[digits_len..];
            if digits_len > 0 && after_digits.starts_with(']') {
                rest = after_digits[1..].trim_start();
                continue;
            }
        }
        return text;
    }
}

fn starts_item_word(chars: &[char], i: usize) -> bool {
    if i + 4 > chars.len() {
        return false;
    }
    let lower = [
        chars[i].to_ascii_lowercase(),
        chars[i + 1].to_ascii_lowercase(),
        chars[i + 2].to_ascii_lowercase(),
        chars[i + 3].to_ascii_lowercase(),
    ];
    if lower != ['i', 't', 'e', 'm'] {
        return false;
    }
    if i > 0 && (chars[i - 1].is_alphanumeric() || chars[i - 1] == '_') {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::{
        cap_line, cut, cut_at_word_boundary, plural_s, plural_word, resolve_item_refs,
        resolve_numbered_item_refs,
    };

    #[test]
    fn cut_takes_the_first_chars() {
        assert_eq!(cut("абвг", 2), "аб");
        assert_eq!(cut("ab", 5), "ab");
        assert_eq!(cut("", 3), "");
    }

    #[test]
    fn cap_line_adds_an_ellipsis_only_when_cut() {
        assert_eq!(cap_line("abcdef", 3), "abc…");
        assert_eq!(cap_line("ab", 3), "ab");
    }

    #[test]
    fn a_word_ending_exactly_at_the_cap_is_kept() {
        assert_eq!(
            cut_at_word_boundary("one two three", 7).as_deref(),
            Some("one two")
        );
        assert_eq!(
            cut_at_word_boundary("one two", 7).as_deref(),
            Some("one two")
        );
        assert_eq!(
            cut_at_word_boundary("one two three", 8).as_deref(),
            Some("one two")
        );
        assert_eq!(cut_at_word_boundary("abcdefgh", 4), None);
    }

    #[test]
    fn a_cyrillic_text_is_cut_at_a_word() {
        assert_eq!(
            cut_at_word_boundary("Трябва да махна предния бюфет", 25).as_deref(),
            Some("Трябва да махна предния")
        );
    }

    #[test]
    fn plural_s_is_empty_for_one() {
        assert_eq!(plural_s(0usize), "s");
        assert_eq!(plural_s(1usize), "");
        assert_eq!(plural_s(2usize), "s");
        assert_eq!(plural_s(1u32), "");
        assert_eq!(plural_s(3u32), "s");
    }

    #[test]
    fn plural_word_adds_only_an_s() {
        assert_eq!(plural_word(0, "topic"), "topics");
        assert_eq!(plural_word(1, "topic"), "topic");
        assert_eq!(plural_word(2, "topic"), "topics");
    }

    /// The titles the lookup knows: number `n` names `"title {n}"`, for 1..=3.
    fn titles(number: usize) -> Option<String> {
        (1..=3).contains(&number).then(|| format!("title {number}"))
    }

    #[test]
    fn every_token_becomes_its_quoted_title() {
        assert_eq!(
            resolve_item_refs("The intention [1] fits [2]", titles).as_deref(),
            Some("The intention \"title 1\" fits \"title 2\"")
        );
        // A tokenless text stays as it is.
        assert_eq!(
            resolve_item_refs("no numbers here", titles).as_deref(),
            Some("no numbers here")
        );
        // A `[` that is not a token stays plain text.
        assert_eq!(
            resolve_item_refs("a [b] and [x1", titles).as_deref(),
            Some("a [b] and [x1")
        );
    }

    #[test]
    fn a_number_the_lookup_does_not_know_invalidates_the_text() {
        assert_eq!(
            resolve_item_refs("the item [9]", titles),
            None,
            "a number outside the known titles drops the text"
        );
        // An empty bracket is not a token; a real one beside it still resolves.
        assert_eq!(
            resolve_item_refs("[] and [1]", titles).as_deref(),
            Some("[] and \"title 1\"")
        );
    }

    /// The bare `item n` form: known → the quoted title, unknown → refused; no
    /// whitespace ("item3"), a number glued to a letter or digit ("item 3D"), a
    /// non-ASCII letter ("item 3я"), a decimal ("item 3.5", "item 3,5"), no digits at
    /// all ("the item is fixed", "the item - fixed") stay text; the text ending on the
    /// number and a sentence-ending "item 3." resolve; a title carrying "item 9" is
    /// inserted as it is — one pass, never rescanned.
    #[test]
    fn a_bare_item_number_is_resolved_or_refused() {
        assert_eq!(
            resolve_item_refs("the item 3 is fixed", titles).as_deref(),
            Some("the \"title 3\" is fixed"),
            "a known bare number becomes the quoted title"
        );
        assert_eq!(
            resolve_item_refs("the Item 3 is fixed", titles).as_deref(),
            Some("the \"title 3\" is fixed"),
            "any ASCII case"
        );
        assert_eq!(
            resolve_item_refs("the item 9 is fixed", titles),
            None,
            "an unknown bare number drops the text"
        );
        assert_eq!(
            resolve_item_refs("item3 stays", titles).as_deref(),
            Some("item3 stays"),
            "no whitespace between stays text"
        );
        assert_eq!(
            resolve_item_refs("item 3D printer", titles).as_deref(),
            Some("item 3D printer"),
            "a number followed by a letter stays text"
        );
        assert_eq!(
            resolve_item_refs("item 3_4", titles).as_deref(),
            Some("item 3_4"),
            "a number followed by _ stays text"
        );
        assert_eq!(
            resolve_item_refs("item 3я stays", titles).as_deref(),
            Some("item 3я stays"),
            "a non-ASCII letter after the number stays text"
        );
        assert_eq!(
            resolve_item_refs("item 3.5 stays", titles).as_deref(),
            Some("item 3.5 stays"),
            "a decimal stays text"
        );
        assert_eq!(
            resolve_item_refs("item 3,5 stays", titles).as_deref(),
            Some("item 3,5 stays"),
            "a comma decimal stays text"
        );
        assert_eq!(
            resolve_item_refs("the item is fixed", titles).as_deref(),
            Some("the item is fixed"),
            "no digits after the word stays text"
        );
        assert_eq!(
            resolve_item_refs("the item - fixed", titles).as_deref(),
            Some("the item - fixed"),
            "a sign after the word stays text"
        );
        assert_eq!(
            resolve_item_refs("see item 3", titles).as_deref(),
            Some("see \"title 3\""),
            "the text ends on the number"
        );
        assert_eq!(
            resolve_item_refs("see item 3.", titles).as_deref(),
            Some("see \"title 3\"."),
            "a sentence-ending period resolves"
        );
        assert_eq!(
            resolve_item_refs("[1]", |n: usize| (n == 1).then(|| "item 9".to_string())),
            Some("\"item 9\"".to_string()),
            "an inserted title is never rescanned"
        );
    }

    #[test]
    fn resolve_numbered_item_refs_replaces_item_word_and_brackets() {
        let lookup = |n: usize| (n == 3).then(|| "Get a Christmas tree stand".to_string());
        assert_eq!(
            resolve_numbered_item_refs("Same purchase as updated item 3", &lookup),
            "Same purchase as updated \"Get a Christmas tree stand\""
        );
        assert_eq!(
            resolve_numbered_item_refs("Same person as updated brother item 3", &lookup),
            "Same person as updated brother \"Get a Christmas tree stand\""
        );
        assert_eq!(
            resolve_numbered_item_refs("Same as [3]", &lookup),
            "Same as \"Get a Christmas tree stand\""
        );
    }
}
