//! Engine Markdown to Telegram HTML. The engine writes a small Markdown (`layout.rs`): `**bold**`,
//! `> ` quote lines, `-# ` small lines and backslash-escaped specials. Those become `<b>`,
//! `<blockquote>` and `<i>`; everything else is HTML-escaped literal text, so italics,
//! backticks and links stay as typed (intended). Split first, convert each part after, so no
//! tag spans two messages.

use crate::split::split_text_utf16;

/// Telegram's limit for one message, in UTF-16 code units.
pub const LIMIT: usize = 4096;

/// The characters `layout::escape` puts a backslash before.
const ESCAPED: [char; 8] = ['\\', '*', '_', '~', '|', '>', '#', '`'];

/// `text` as the HTML parts to send: split at [`LIMIT`] on line breaks, then converted.
pub fn to_parts(text: &str) -> Vec<String> {
    split_text_utf16(text, LIMIT)
        .iter()
        .map(|p| convert(p))
        .collect()
}

/// One part of engine Markdown as Telegram HTML.
pub fn convert(text: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut quote: Vec<String> = Vec::new();
    for line in text.split('\n') {
        if let Some(rest) = line.strip_prefix("> ") {
            quote.push(inline(rest));
            continue;
        }
        flush_quote(&mut quote, &mut out);
        match line.strip_prefix("-# ") {
            Some(rest) => out.push(format!("<i>{}</i>", inline(rest))),
            None => out.push(inline(line)),
        }
    }
    flush_quote(&mut quote, &mut out);
    out.join("\n")
}

/// Closes a run of quote lines into one blockquote.
fn flush_quote(quote: &mut Vec<String>, out: &mut Vec<String>) {
    if !quote.is_empty() {
        out.push(format!("<blockquote>{}</blockquote>", quote.join("\n")));
        quote.clear();
    }
}

/// Inline text: bold spans and escapes handled, the rest HTML-escaped.
fn inline(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' if chars.get(i + 1).is_some_and(|c| ESCAPED.contains(c)) => {
                push_escaped(&mut out, chars[i + 1]);
                i += 2;
            }
            '*' if chars.get(i + 1) == Some(&'*') => match closing_bold(&chars, i + 2) {
                Some(end) if end > i + 2 => {
                    let inner: String = chars[i + 2..end].iter().collect();
                    out.push_str("<b>");
                    out.push_str(&inline(&inner));
                    out.push_str("</b>");
                    i = end + 2;
                }
                _ => {
                    out.push_str("**");
                    i += 2;
                }
            },
            c => {
                push_escaped(&mut out, c);
                i += 1;
            }
        }
    }
    out
}

/// The index of the next unescaped `**` at or after `from`.
fn closing_bold(chars: &[char], from: usize) -> Option<usize> {
    let mut i = from;
    while i < chars.len() {
        if chars[i] == '\\' && chars.get(i + 1).is_some_and(|c| ESCAPED.contains(c)) {
            i += 2;
        } else if chars[i] == '*' && chars.get(i + 1) == Some(&'*') {
            return Some(i);
        } else {
            i += 1;
        }
    }
    None
}

/// One character, HTML-escaped.
fn push_escaped(out: &mut String, c: char) {
    match c {
        '&' => out.push_str("&amp;"),
        '<' => out.push_str("&lt;"),
        '>' => out.push_str("&gt;"),
        c => out.push(c),
    }
}
