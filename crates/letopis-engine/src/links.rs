//! Finding links in message text — the engine's one URL finder: the answer's URL
//! filter, the check question's allowed list and the enrichment's link pages all read
//! through it. A small copy of the spike's `links.find_urls`: the engine can't depend on
//! `letopis-fetch` (rule R1), and finding a URL needs no fetching.

use std::collections::HashSet;
use std::ops::Range;

/// Trailing punctuation that is never part of the URL itself.
const TRAILING: &[char] = &['.', ',', ';', ':', '!', '?', '*'];

/// The next URL scheme start at or after `from`: `http://` or `https://` in any
/// ASCII case, as (start, scheme length). Scanning bytes is ASCII-safe: a multi-byte
/// character never contains an ASCII byte, and every scheme character is ASCII.
fn scheme_at(text: &str, from: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut at = from;
    while at < bytes.len() {
        if bytes[at] == b'h' || bytes[at] == b'H' {
            if bytes[at..]
                .get(..8)
                .is_some_and(|head| head.eq_ignore_ascii_case(b"https://"))
            {
                return Some((at, 8));
            }
            if bytes[at..]
                .get(..7)
                .is_some_and(|head| head.eq_ignore_ascii_case(b"http://"))
            {
                return Some((at, 7));
            }
        }
        at += 1;
    }
    None
}

/// The places of every URL occurrence in `text`, trimmed, in order — the finder's
/// raw answer. A URL starts at `http://` or `https://` (the scheme matches in any
/// ASCII case) and ends at the first of: whitespace, `<`, `>`, `"`, `'`, backtick,
/// backslash, a `**` (bold markers — a single `*` is part of the URL, as in an
/// archive's `web/*/example.com`), or a `)` `]` `}` that has no matching opener of its
/// own kind inside the URL so far — `(`/`)`, `[`/`]`, `{`/`}` stack by kind, and a
/// closer that does not match the last opener ends the URL — so in `[https://a](https://b)`
/// both are found. Trailing `. , ; : ! ? *` are cut, and a URL trimmed down to its scheme
/// is not one. Scanning goes on from where a URL ended, so a scheme nested inside one is
/// not found again. The finder only finds: what follows a URL is never run into it.
pub fn url_spans(text: &str) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    let mut search_from = 0;
    while let Some((start, scheme_len)) = scheme_at(text, search_from) {
        // Scan from after the scheme: the URL ends at the first terminator.
        let mut end = text.len();
        let mut open: Vec<char> = Vec::new();
        for (index, c) in text[start + scheme_len..].char_indices() {
            let at = start + scheme_len + index;
            if c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | '`' | '\\') {
                end = at;
                break;
            }
            match c {
                '(' | '[' | '{' => open.push(c),
                ')' | ']' | '}' => {
                    let expected = match c {
                        ')' => '(',
                        ']' => '[',
                        _ => '{',
                    };
                    if open.last() != Some(&expected) {
                        end = at;
                        break;
                    }
                    open.pop();
                }
                // `**` ends the URL (bold markers); a single `*` is part of the
                // URL, as in an archive's `web/*/example.com`.
                '*' if text[at + 1..].starts_with('*') => {
                    end = at;
                    break;
                }
                _ => {}
            }
        }
        // Trim first: a URL trimmed down to its scheme has nothing after the
        // scheme and is not a URL.
        let trimmed = text[start..end].trim_end_matches(TRAILING);
        if trimmed.len() > scheme_len {
            out.push(start..start + trimmed.len());
        }
        // Go on from where the URL ended: a scheme nested inside it is not
        // scanned again.
        search_from = end;
    }
    out
}

/// The http and https URLs in `text`, in order, without duplicates — [`url_spans`]
/// cut to their text, the URL as it is written.
pub fn find_urls(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for span in url_spans(text) {
        let url = &text[span];
        if seen.insert(url.to_string()) {
            out.push(url.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::find_urls;

    #[test]
    fn finds_urls_in_order_without_duplicates() {
        let text = "see https://a.example/one and https://b.example/two, then a.example again: \
https://a.example/one";
        assert_eq!(
            find_urls(text),
            vec![
                "https://a.example/one".to_string(),
                "https://b.example/two".to_string(),
            ]
        );
    }

    #[test]
    fn trims_trailing_punctuation() {
        let text = "go to https://shop.example/item! or https://shop.example/other.";
        assert_eq!(
            find_urls(text),
            vec![
                "https://shop.example/item".to_string(),
                "https://shop.example/other".to_string(),
            ]
        );
    }

    #[test]
    fn stops_at_brackets_and_quotes() {
        let text =
            "(https://wrapped.example/x) \"https://quoted.example/y\" <https://tag.example/z>";
        assert_eq!(
            find_urls(text),
            vec![
                "https://wrapped.example/x".to_string(),
                "https://quoted.example/y".to_string(),
                "https://tag.example/z".to_string(),
            ]
        );
    }

    /// Parentheses that balance inside the URL stay in it; an unmatched closer ends the
    /// URL; a markdown link's two URLs are both found; an unbalanced opener at the very
    /// end is kept (it never closes); Cyrillic around and inside a URL is ordinary text,
    /// not a terminator.
    #[test]
    fn balanced_parentheses_stay_in_the_url() {
        assert_eq!(
            find_urls("see https://en.wikipedia.org/wiki/Foo_(bar) now"),
            vec!["https://en.wikipedia.org/wiki/Foo_(bar)".to_string()]
        );
        assert_eq!(
            find_urls("(see https://example.org/x)"),
            vec!["https://example.org/x".to_string()]
        );
        assert_eq!(
            find_urls("[t](https://example.org/y)"),
            vec!["https://example.org/y".to_string()]
        );
        assert_eq!(
            find_urls("(https://example.org/wiki/Foo_(bar))."),
            vec!["https://example.org/wiki/Foo_(bar)".to_string()]
        );
        assert_eq!(
            find_urls("[https://a.example/x](https://b.example/y)"),
            vec![
                "https://a.example/x".to_string(),
                "https://b.example/y".to_string(),
            ]
        );
        assert_eq!(
            find_urls("Смотри https://ru.example/страница там"),
            vec!["https://ru.example/страница".to_string()]
        );
        assert_eq!(
            find_urls("link https://example.org/x(abc"),
            vec!["https://example.org/x(abc".to_string()]
        );
    }

    /// Brackets match by kind: a closer of another kind ends the URL; balanced
    /// ones of any kind stay in it — square brackets, curly braces and an IPv6
    /// address included.
    #[test]
    fn brackets_match_by_kind() {
        assert_eq!(
            find_urls("see https://example.org/x(a] now"),
            vec!["https://example.org/x(a".to_string()]
        );
        assert_eq!(
            find_urls("see https://example.org/x} now"),
            vec!["https://example.org/x".to_string()]
        );
        assert_eq!(
            find_urls("see https://example.org/p?x[1]=good now"),
            vec!["https://example.org/p?x[1]=good".to_string()]
        );
        assert_eq!(
            find_urls("see https://example.org/p/{id} now"),
            vec!["https://example.org/p/{id}".to_string()]
        );
        assert_eq!(
            find_urls("go to http://[::1]:8080/ now"),
            vec!["http://[::1]:8080/".to_string()]
        );
    }

    /// A URL trimmed down to its scheme is not a URL: nothing is pushed, so
    /// `keep_shown_urls` never removes a bare scheme from every URL of the answer.
    #[test]
    fn a_url_trimmed_to_its_scheme_is_not_a_url() {
        assert!(find_urls("see https://...").is_empty());
        assert!(find_urls("see http://.").is_empty());
        assert!(find_urls("just http:// and https:// here").is_empty());
    }

    /// A nested scheme is one URL: scanning goes on from where the URL ended,
    /// not from inside it.
    #[test]
    fn a_nested_scheme_is_one_url() {
        assert_eq!(
            find_urls("https://web.archive.org/web/2020/https://example.com/x"),
            vec!["https://web.archive.org/web/2020/https://example.com/x".to_string()]
        );
    }

    /// Every terminator ends the URL: backtick, backslash, both quotes, both
    /// angle brackets.
    #[test]
    fn every_terminator_ends_the_url() {
        for term in ['`', '\\', '\'', '"', '<', '>'] {
            let text = format!("see https://example.org/x{term} then more text");
            assert_eq!(
                find_urls(&text),
                vec!["https://example.org/x".to_string()],
                "the {term} ends the URL"
            );
        }
    }

    /// The scheme matches in any ASCII case; the URL is returned as it is written.
    #[test]
    fn the_scheme_matches_in_any_case() {
        assert_eq!(
            find_urls("see HTTPS://Example.COM/X now"),
            vec!["HTTPS://Example.COM/X".to_string()]
        );
    }

    /// The finder only finds: a tail after the URL is never run into it — `(u)?`,
    /// `"u"?`, `(u)тут` and `u's` all give `u` alone.
    #[test]
    fn the_finder_only_finds() {
        let u = "https://shop.example/x";
        for text in [
            format!("({u})?"),
            format!("\"{u}\"?"),
            format!("({u})тут"),
            format!("{u}'s"),
        ] {
            assert_eq!(find_urls(&text), vec![u.to_string()], "in {text:?}");
        }
    }

    /// Bold and angle-bracket markers are punctuation, never part of the URL:
    /// `**https://shown/x**` gives `https://shown/x`, and `*u*.` and `<u>` give `u`.
    #[test]
    fn bold_and_angle_markers_are_not_urls() {
        let u = "https://shown/x";
        assert_eq!(find_urls(&format!("**{u}**")), vec![u.to_string()]);
        assert_eq!(find_urls(&format!("*{u}*.")), vec![u.to_string()]);
        assert_eq!(find_urls(&format!("<{u}>")), vec![u.to_string()]);
    }

    /// A single `*` is part of the URL (an archive's wildcard); only `**` ends it,
    /// and a trailing `*` is trimmed like the other punctuation.
    #[test]
    fn a_single_star_stays_in_the_url() {
        assert_eq!(
            find_urls("https://web.archive.org/web/*/example.com"),
            vec!["https://web.archive.org/web/*/example.com".to_string()]
        );
        assert_eq!(
            find_urls("https://shown/x*@evil.example"),
            vec!["https://shown/x*@evil.example".to_string()]
        );
        let u = "https://shown/x";
        assert_eq!(find_urls(&format!("{u}*")), vec![u.to_string()]);
    }

    #[test]
    fn only_http_and_https() {
        assert!(find_urls("ftp://files.example/x").is_empty());
        assert!(find_urls("www.example.org without a scheme").is_empty());
        assert_eq!(
            find_urls("http://plain.example/a").len(),
            1,
            "plain http counts too"
        );
        // A bare scheme with nothing after it is not a URL.
        assert!(find_urls("just http:// and https:// here").is_empty());
    }

    #[test]
    fn empty_text_has_no_urls() {
        assert!(find_urls("").is_empty());
        assert!(find_urls("no links here at all").is_empty());
    }
}
