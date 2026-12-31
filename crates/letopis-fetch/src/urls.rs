//! Finding URLs in plain text.

/// The schemes a found URL may start with.
const SCHEMES: [&str; 2] = ["http://", "https://"];

/// Trailing punctuation trimmed from a found URL (`.,;:!?>`).
const TRIM_TAIL: [char; 6] = ['.', ',', ';', ':', '!', '?'];

/// Finds every http(s) URL in `text`, in order of appearance, trailing punctuation
/// trimmed, de-duplicated.
pub fn find_urls(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut rest = text;
    while let Some(start) = scheme_start(rest) {
        let from_scheme = &rest[start..];
        // A URL stops at whitespace or at a character a URL cannot hold.
        let end = from_scheme
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '(' | ')' | '"' | '\''))
            .unwrap_or(from_scheme.len());
        let url = from_scheme[..end].trim_end_matches(TRIM_TAIL).to_string();
        if !found.contains(&url) {
            found.push(url);
        }
        rest = &from_scheme[end..];
    }
    found
}

/// The earliest position where an http or https scheme starts, if any.
fn scheme_start(text: &str) -> Option<usize> {
    let mut best: Option<usize> = None;
    for scheme in SCHEMES {
        if let Some(pos) = text.find(scheme) {
            best = Some(best.map_or(pos, |earlier: usize| earlier.min(pos)));
        }
    }
    best
}
