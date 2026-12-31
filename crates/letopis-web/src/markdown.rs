//! The small safe Markdown renderer, used for item bodies: it builds
//! `maud` markup from the text and never passes raw HTML through, so there is
//! no injection path and no third-party Markdown crate to audit. Blocks:
//! fenced code, headings (`#`, `##`, `###` → h3, h4, h5), unordered and
//! ordered lists, quotes and paragraphs. Inline markup (code, bold, italic,
//! links) is parsed inside paragraphs, headings, list items and quotes.

use maud::{Markup, html};

/// The most characters one render takes: input longer than that is cut by
/// characters and followed by a `(cut)` note paragraph.
pub const MAX_RENDER_CHARS: usize = 20_000;

/// Renders Markdown source to `maud` markup. Line endings normalize first
/// (`\r\n` and `\r` to `\n`); input over [`MAX_RENDER_CHARS`] is cut by
/// characters and the cut is noted after the content. Every piece of source
/// text goes in as escaped text — raw HTML never reaches the markup.
#[must_use]
pub fn render(src: &str) -> Markup {
    let normalized = src.replace("\r\n", "\n").replace('\r', "\n");
    let (text, cut) = if normalized.chars().count() > MAX_RENDER_CHARS {
        (normalized.chars().take(MAX_RENDER_CHARS).collect(), true)
    } else {
        (normalized, false)
    };
    let blocks = blocks(&text);
    html! {
        @for block in &blocks {
            @match block {
                Block::Paragraph(text) => { p { (inline(text, 0)) } }
                Block::Heading(level, text) => {
                    @match level {
                        3 => { h3 { (inline(text, 0)) } }
                        4 => { h4 { (inline(text, 0)) } }
                        _ => { h5 { (inline(text, 0)) } }
                    }
                }
                Block::Code(code) => { pre { code { (code) } } }
                Block::List { ordered, items } => {
                    @if *ordered {
                        ol { @for item in items { li { (inline(item, 0)) } } }
                    } @else {
                        ul { @for item in items { li { (inline(item, 0)) } } }
                    }
                }
                Block::Quote(text) => { blockquote { p { (inline(text, 0)) } } }
            }
        }
        @if cut {
            p class="md-cut" { "(cut)" }
        }
    }
}

/// One block of the source, as parsed by [`blocks`].
enum Block {
    /// `#`, `##`, `###` followed by a space: the level (3, 4, 5) and the text.
    Heading(u8, String),
    /// Fenced code: escaped literal text, newlines kept.
    Code(String),
    /// Consecutive list lines of one kind; items hold inline markup only.
    List { ordered: bool, items: Vec<String> },
    /// Consecutive `> ` lines joined into one paragraph.
    Quote(String),
    /// Consecutive other lines joined by one space.
    Paragraph(String),
}

/// Splits the normalized source into blocks. A blank line ends a block; a
/// heading line, and the first line of a fence, list or quote, always starts
/// a new block even without a blank line before it, so a paragraph never
/// swallows a `- x` or `> x` on the next line.
fn blocks(src: &str) -> Vec<Block> {
    let lines: Vec<&str> = src.split('\n').collect();
    let mut blocks: Vec<Block> = Vec::new();
    let mut para: Vec<String> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.trim().is_empty() {
            flush(&mut para, &mut blocks);
            i += 1;
            continue;
        }
        if line.starts_with("```") {
            flush(&mut para, &mut blocks);
            i += 1;
            let mut code: Vec<String> = Vec::new();
            while i < lines.len() && !lines[i].starts_with("```") {
                code.push(lines[i].to_string());
                i += 1;
            }
            if i < lines.len() {
                i += 1; // the closing fence; an unclosed fence already ran to the end
            }
            blocks.push(Block::Code(code.join("\n")));
            continue;
        }
        if let Some((level, text)) = heading(line) {
            flush(&mut para, &mut blocks);
            blocks.push(Block::Heading(level, text.to_string()));
            i += 1;
            continue;
        }
        if let Some((ordered, text)) = list_item(line) {
            flush(&mut para, &mut blocks);
            let mut items = vec![text.to_string()];
            i += 1;
            while i < lines.len() {
                match list_item(lines[i]) {
                    Some((same, item)) if same == ordered => {
                        items.push(item.to_string());
                        i += 1;
                    }
                    _ => break,
                }
            }
            blocks.push(Block::List { ordered, items });
            continue;
        }
        if let Some(text) = line.strip_prefix("> ") {
            flush(&mut para, &mut blocks);
            let mut joined = vec![text.to_string()];
            i += 1;
            while i < lines.len() {
                match lines[i].strip_prefix("> ") {
                    Some(next) => {
                        joined.push(next.to_string());
                        i += 1;
                    }
                    None => break,
                }
            }
            blocks.push(Block::Quote(joined.join(" ")));
            continue;
        }
        para.push(line.to_string());
        i += 1;
    }
    flush(&mut para, &mut blocks);
    blocks
}

/// `#`, `##`, `###` followed by a space: the level (h3, h4, h5) and the rest
/// of the line. More hashes, or no space after them, is not a heading.
fn heading(line: &str) -> Option<(u8, &str)> {
    let hashes = line.chars().take_while(|c| *c == '#').count();
    if hashes == 0 || hashes > 3 {
        return None;
    }
    let rest = line.get(hashes..)?.strip_prefix(' ')?;
    Some((hashes as u8 + 2, rest))
}

/// A `- ` or `* ` line (unordered) or a digits-then-`. ` line (ordered):
/// `(ordered, item text)`.
fn list_item(line: &str) -> Option<(bool, &str)> {
    if let Some(text) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
        return Some((false, text));
    }
    let digits = line.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    Some((true, line.get(digits..)?.strip_prefix(". ")?))
}

/// Pushes the collected paragraph lines as one paragraph; empty holds nothing.
fn flush(para: &mut Vec<String>, blocks: &mut Vec<Block>) {
    if !para.is_empty() {
        blocks.push(Block::Paragraph(para.join(" ")));
        para.clear();
    }
}

/// The inline marker kinds; each carries its own "closer search failed" memo.
const CODE: usize = 0;
const BOLD: usize = 1;
const STAR: usize = 2;
const UNDER: usize = 3;
const LINK: usize = 4;
const KINDS: usize = 5;

/// Inline markup is parsed at most this deep: content at this depth is plain
/// text, so a hostile body cannot recurse deeply.
const MAX_DEPTH: usize = 2;

/// One inline marker's outcome at its position.
enum Outcome {
    /// Literal text, no search ran (the opener is invalid): no memo.
    Literal,
    /// The closer search ran to the end and found nothing: memo the kind.
    SearchFailed,
    /// The span through `end` became this markup.
    Markup { end: usize, markup: Markup },
}

/// Inline markup in one left-to-right pass: `` `code` ``, `**bold**`,
/// `*italic*`, `_italic_` and `[text](url)`. A marker with no closing partner
/// stays literal text. Bold, italic and link content is parsed once more
/// ([`MAX_DEPTH`] deep, then plain text). When a closer search for a marker
/// kind fails, the kind is remembered and every later marker of that kind is
/// literal without searching again — linear time. Every piece of source text
/// goes in as escaped text built with `html!`; `PreEscaped` never touches it.
fn inline(src: &str, depth: usize) -> Markup {
    if depth >= MAX_DEPTH {
        return html! { (src) };
    }
    let mut parts: Vec<Markup> = Vec::new();
    let mut failed = [false; KINDS];
    let mut start = 0;
    let mut i = 0;
    while i < src.len() {
        let kind = match src.as_bytes()[i] {
            b'`' => CODE,
            b'*' if src[i + 1..].starts_with('*') => BOLD,
            b'*' => STAR,
            b'_' => UNDER,
            b'[' => LINK,
            _ => {
                i += 1;
                continue;
            }
        };
        let outcome = if failed[kind] {
            Outcome::Literal
        } else {
            marker(src, i, kind, depth)
        };
        match outcome {
            Outcome::Literal => i += 1,
            Outcome::SearchFailed => {
                failed[kind] = true;
                i += 1;
            }
            Outcome::Markup { end, markup } => {
                if start < i {
                    parts.push(html! { (&src[start..i]) });
                }
                parts.push(markup);
                start = end;
                i = end;
            }
        }
    }
    if start < src.len() {
        parts.push(html! { (&src[start..]) });
    }
    html! { @for part in parts { (part) } }
}

/// The marker at `i` of `kind`, parsed at this depth.
fn marker(src: &str, i: usize, kind: usize, depth: usize) -> Outcome {
    match kind {
        CODE => code_marker(src, i),
        BOLD => bold_marker(src, i, depth),
        STAR => star_marker(src, i, depth),
        UNDER => under_marker(src, i, depth),
        _ => link_marker(src, i, depth),
    }
}

/// Whether the char at `pos` exists and is not whitespace — the opener's
/// edge rule.
fn opens(src: &str, pos: usize) -> bool {
    src[pos..]
        .chars()
        .next()
        .is_some_and(|c| !c.is_whitespace())
}

/// The first `byte` at or after `from` whose previous char is not whitespace
/// — the closer's edge rule.
fn byte_closer(src: &str, from: usize, byte: u8) -> Option<usize> {
    let mut j = from;
    while j < src.len() {
        if src.as_bytes()[j] == byte
            && src[..j]
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_whitespace())
        {
            return Some(j);
        }
        j += 1;
    }
    None
}

/// `` `code` ``: the content is literal escaped text, never parsed further.
fn code_marker(src: &str, i: usize) -> Outcome {
    if !opens(src, i + 1) {
        return Outcome::Literal;
    }
    match byte_closer(src, i + 1, b'`') {
        Some(end) => Outcome::Markup {
            end: end + 1,
            markup: html! { code { (&src[i + 1..end]) } },
        },
        None => Outcome::SearchFailed,
    }
}

/// `**bold**`: the opener is two stars with a non-whitespace char after them,
/// the closer two stars with a non-whitespace char before them.
fn bold_marker(src: &str, i: usize, depth: usize) -> Outcome {
    if !opens(src, i + 2) {
        return Outcome::Literal;
    }
    match bold_closer(src, i + 2) {
        Some(end) => Outcome::Markup {
            end: end + 2,
            markup: html! { strong { (inline(&src[i + 2..end], depth + 1)) } },
        },
        None => Outcome::SearchFailed,
    }
}

/// The first `**` at or after `from` whose previous char is not whitespace.
fn bold_closer(src: &str, from: usize) -> Option<usize> {
    let mut j = from;
    while j + 1 < src.len() {
        if src.as_bytes()[j] == b'*'
            && src.as_bytes()[j + 1] == b'*'
            && src[..j]
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_whitespace())
        {
            return Some(j);
        }
        j += 1;
    }
    None
}

/// `*italic*`: the opener needs a non-whitespace char after it, the closer a
/// star with a non-whitespace char before it.
fn star_marker(src: &str, i: usize, depth: usize) -> Outcome {
    if !opens(src, i + 1) {
        return Outcome::Literal;
    }
    match byte_closer(src, i + 1, b'*') {
        Some(end) => Outcome::Markup {
            end: end + 1,
            markup: html! { em { (inline(&src[i + 1..end], depth + 1)) } },
        },
        None => Outcome::SearchFailed,
    }
}

/// `_italic_`: opens only at the start or after a non-alphanumeric char and
/// closes only before the end or a non-alphanumeric char, so `snake_case_name`
/// and `2 * 3 * 4` stay literal.
fn under_marker(src: &str, i: usize, depth: usize) -> Outcome {
    let opened = i == 0
        || src[..i]
            .chars()
            .next_back()
            .is_some_and(|c| !c.is_alphanumeric());
    if !opened || !opens(src, i + 1) {
        return Outcome::Literal;
    }
    match under_closer(src, i + 1) {
        Some(end) => Outcome::Markup {
            end: end + 1,
            markup: html! { em { (inline(&src[i + 1..end], depth + 1)) } },
        },
        None => Outcome::SearchFailed,
    }
}

/// The first `_` at or after `from` with a non-whitespace char before it and
/// the end or a non-alphanumeric char after it.
fn under_closer(src: &str, from: usize) -> Option<usize> {
    let mut j = from;
    while j < src.len() {
        if src.as_bytes()[j] == b'_'
            && src[..j]
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_whitespace())
            && src[j + 1..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_alphanumeric())
        {
            return Some(j);
        }
        j += 1;
    }
    None
}

/// `[text](url)`: the text runs to the first `]` immediately followed by `(`,
/// the url to the first `)`. The url must start with `http://`, `https://` or
/// `mailto:` as written and hold no whitespace, control char or `<`; anything
/// else — and the `!` of an image — renders the whole span as literal text.
fn link_marker(src: &str, i: usize, depth: usize) -> Outcome {
    let image = i > 0 && src[..i].ends_with('!');
    let Some(text_end) = bracket_close(src, i + 1) else {
        return Outcome::SearchFailed;
    };
    let Some(url_end) = src[text_end + 2..].find(')').map(|p| text_end + 2 + p) else {
        return Outcome::SearchFailed;
    };
    let end = url_end + 1;
    let url = &src[text_end + 2..url_end];
    if image || !url_ok(url) {
        return Outcome::Markup {
            end,
            markup: html! { (&src[i..end]) },
        };
    }
    Outcome::Markup {
        end,
        markup: html! {
            a href=(url) rel="noopener noreferrer nofollow" {
                (inline(&src[i + 1..text_end], depth + 1))
            }
        },
    }
}

/// The first `]` at or after `from` immediately followed by `(`.
fn bracket_close(src: &str, from: usize) -> Option<usize> {
    let mut j = from;
    while j + 1 < src.len() {
        if src.as_bytes()[j] == b']' && src.as_bytes()[j + 1] == b'(' {
            return Some(j);
        }
        j += 1;
    }
    None
}

/// The url check: the scheme as written (case-sensitive lower-case), then no
/// whitespace, control char or `<` anywhere in it.
fn url_ok(url: &str) -> bool {
    (url.starts_with("http://") || url.starts_with("https://") || url.starts_with("mailto:"))
        && !url
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '<')
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Renders to the plain string the assertions compare against.
    fn render_str(src: &str) -> String {
        render(src).into_string()
    }

    #[test]
    fn two_paragraphs_and_a_joined_line() {
        assert_eq!(render_str("a\nb\n\nc"), "<p>a b</p><p>c</p>");
    }

    #[test]
    fn headings_map_to_h3_h4_h5_and_four_hashes_stay_text() {
        // The heading line starts its own block without a blank line before it.
        assert_eq!(
            render_str("# a\n## b\n### c\n#### d\nplain\n# edge"),
            "<h3>a</h3><h4>b</h4><h5>c</h5><p>#### d plain</p><h3>edge</h3>"
        );
    }

    #[test]
    fn lists_quotes_and_ordered_lists() {
        // Each block edge holds without a blank line between the blocks.
        assert_eq!(
            render_str("p1\n- a\n- b\n> q\n1. x\n2. y"),
            "<p>p1</p><ul><li>a</li><li>b</li></ul><blockquote><p>q</p></blockquote><ol><li>x</li><li>y</li></ol>"
        );
    }

    #[test]
    fn a_fenced_block_is_literal_and_escaped() {
        assert_eq!(
            render_str("```\n**x**\n<b>\n```"),
            "<pre><code>**x**\n&lt;b&gt;</code></pre>"
        );
        // Text after the opening fence's backticks is dropped, never a class.
        assert_eq!(
            render_str("``` rust\n**x**\n```"),
            "<pre><code>**x**</code></pre>"
        );
        // The fence starts its own block without a blank line before it.
        assert_eq!(
            render_str("text\n```\nc\n```"),
            "<p>text</p><pre><code>c</code></pre>"
        );
    }

    #[test]
    fn an_unclosed_fence_runs_to_the_end() {
        assert_eq!(render_str("```\na\nb"), "<pre><code>a\nb</code></pre>");
    }

    #[test]
    fn crlf_is_handled() {
        assert_eq!(render_str("a\r\nb\r\nc\rd"), "<p>a b c d</p>");
    }

    #[test]
    fn input_over_the_cap_is_cut_with_a_note() {
        let long = format!("{}TAIL", "x".repeat(MAX_RENDER_CHARS + 100));
        let text = render_str(&long);
        assert!(text.starts_with("<p>"), "{text}");
        assert!(
            text.ends_with("</p><p class=\"md-cut\">(cut)</p>"),
            "{text}"
        );
        assert!(!text.contains("TAIL"), "{text}");
    }

    #[test]
    fn bold_italic_and_code() {
        assert_eq!(
            render_str("**bold** *it* `code` _under_"),
            "<p><strong>bold</strong> <em>it</em> <code>code</code> <em>under</em></p>"
        );
        // Bold and italic content is parsed once more for code and links.
        assert_eq!(
            render_str("**bold _in_ and `c`**"),
            "<p><strong>bold <em>in</em> and <code>c</code></strong></p>"
        );
    }

    #[test]
    fn an_unclosed_marker_stays_literal() {
        assert_eq!(
            render_str("**unclosed and *open"),
            "<p>**unclosed and *open</p>"
        );
        assert_eq!(render_str("`unclosed"), "<p>`unclosed</p>");
        assert_eq!(render_str("[unclosed"), "<p>[unclosed</p>");
    }

    #[test]
    fn https_http_and_mailto_links_become_anchors_with_rel() {
        let rel = " rel=\"noopener noreferrer nofollow\"";
        let expected = format!(
            "<p><a href=\"https://x.y\"{rel}>a</a> <a href=\"http://z\"{rel}>b</a> <a href=\"mailto:e@f.g\"{rel}>c</a></p>"
        );
        assert_eq!(
            render_str("[a](https://x.y) [b](http://z) [c](mailto:e@f.g)"),
            expected
        );
    }

    #[test]
    fn javascript_data_relative_and_empty_urls_stay_text() {
        for src in [
            "[x](javascript:alert(1))",
            "[x](data:text/html,y)",
            "[x](/relative)",
            "[x](#anchor)",
            "[x]()",
        ] {
            let text = render_str(src);
            assert!(!text.contains("<a"), "{text}");
            assert_eq!(text, format!("<p>{src}</p>"));
        }
    }

    #[test]
    fn images_are_literal() {
        let text = render_str("![a](https://x.y)");
        assert!(!text.contains("<a"), "{text}");
        assert!(!text.contains("<img"), "{text}");
        assert_eq!(text, "<p>![a](https://x.y)</p>");
    }

    #[test]
    fn urls_with_whitespace_or_odd_case_stay_text() {
        for src in [
            "[a](https://x y)",
            "[a](JavaScript:x)",
            "[a]( https://x)",
            "[a](&#106;avascript:x)",
        ] {
            let text = render_str(src);
            assert!(!text.contains("<a"), "{text}");
        }
        assert_eq!(
            render_str("[a](&#106;avascript:x)"),
            "<p>[a](&amp;#106;avascript:x)</p>"
        );
    }

    #[test]
    fn snake_case_and_spaced_stars_stay_literal() {
        assert_eq!(
            render_str("snake_case_name and 2 * 3 * 4"),
            "<p>snake_case_name and 2 * 3 * 4</p>"
        );
        assert_eq!(render_str("_ok_ a_"), "<p><em>ok</em> a_</p>");
    }

    #[test]
    fn a_quote_in_a_url_cannot_break_the_attribute() {
        let text = render_str("[a](https://x.y/\"onmouseover=\"z)");
        assert!(
            text.contains("href=\"https://x.y/&quot;onmouseover=&quot;z\""),
            "{text}"
        );
        assert_eq!(text.matches("<a ").count(), 1, "{text}");
    }

    #[test]
    fn deep_nesting_is_capped() {
        let start = std::time::Instant::now();
        let text = render_str(&"*".repeat(10_000));
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
        assert!(text.starts_with("<p>") && text.ends_with("</p>"), "{text}");
    }

    #[test]
    fn hostile_repetition_is_not_quadratic() {
        let cases = [
            "*".repeat(20_000),
            "_".repeat(20_000),
            "`".repeat(20_000),
            "[".repeat(20_000),
            "[a](".repeat(5_000),
            "**a ".repeat(4_000),
        ];
        for case in cases {
            let start = std::time::Instant::now();
            let _ = render_str(&case);
            assert!(
                start.elapsed() < std::time::Duration::from_secs(2),
                "a hostile case took too long"
            );
        }
    }

    /// The tag names this renderer writes; every `<` in the output must start
    /// one of them, closing tags included.
    const RENDERER_TAGS: &[&str] = &[
        "p",
        "h3",
        "h4",
        "h5",
        "ul",
        "ol",
        "li",
        "blockquote",
        "pre",
        "code",
        "strong",
        "em",
        "a",
    ];

    /// Checks every `<` in `text` starts a renderer tag.
    fn only_renderer_tags(text: &str) {
        let mut rest = text;
        while let Some(pos) = rest.find('<') {
            let after = &rest[pos + 1..];
            let closing = after.starts_with('/');
            let name: String = after
                .trim_start_matches('/')
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            assert!(
                RENDERER_TAGS.contains(&name.as_str()),
                "unexpected tag <{name}> in {text}"
            );
            rest = &after[name.len() + usize::from(closing)..];
        }
    }

    /// Every `href="` value in `text`: it starts with `http://`, `https://` or
    /// `mailto:` and holds no raw `"`, `<` or `>`; every `<a ` tag is exactly
    /// `<a href="…" rel="noopener noreferrer nofollow">`.
    fn check_anchors(text: &str) {
        let mut rest = text;
        while let Some(pos) = rest.find("href=\"") {
            let after = &rest[pos + 6..];
            let end = after.find('"').expect("the href closes");
            let value = &after[..end];
            assert!(
                value.starts_with("http://")
                    || value.starts_with("https://")
                    || value.starts_with("mailto:"),
                "{text}"
            );
            assert!(
                !value.contains('"') && !value.contains('<') && !value.contains('>'),
                "{text}"
            );
            rest = &after[end + 1..];
        }
        let mut rest = text;
        while let Some(pos) = rest.find("<a ") {
            let after = &rest[pos..];
            let end = after.find('>').expect("the anchor closes");
            let tag = &after[..=end];
            let value = tag
                .strip_prefix("<a href=\"")
                .and_then(|value| value.strip_suffix("\" rel=\"noopener noreferrer nofollow\">"))
                .unwrap_or_else(|| panic!("unexpected anchor {tag} in {text}"));
            assert!(
                value.starts_with("http://")
                    || value.starts_with("https://")
                    || value.starts_with("mailto:"),
                "{text}"
            );
            rest = &after[end + 1..];
        }
    }

    #[test]
    fn raw_html_is_escaped_everywhere() {
        let text = render_str(concat!(
            "<script>alert(1)</script>\n",
            "# <img src=x onerror=alert(1)>\n",
            "- <a href=\"javascript:x\">\n",
            "> **<script>alert(2)</script>**\n",
            "[<b>text](https://x.y)"
        ));
        assert!(text.contains("&lt;script&gt;"), "{text}");
        assert!(!text.contains("<script"), "{text}");
        assert!(!text.contains("<img"), "{text}");
        // `onerror=` only ever appears inside the fully escaped img tag text.
        assert_eq!(
            text.matches("onerror=").count(),
            text.matches("&lt;img src=x onerror=alert(1)&gt;").count(),
            "{text}"
        );
        assert!(
            text.contains(
                "<a href=\"https://x.y\" rel=\"noopener noreferrer nofollow\">&lt;b&gt;text</a>"
            ),
            "{text}"
        );
        only_renderer_tags(&text);
    }

    #[test]
    fn hostile_links_never_reach_an_href() {
        let sources = [
            "javascript:alert(1)",
            "JaVaScRiPt:alert(1)",
            "java\tscript:alert(1)",
            "vbscript:msgbox(1)",
            "data:text/html,x",
            "//evil.example",
            "\u{0}javascript:alert(1)",
            "https://x.y/\"onmouseover=\"z",
            "https://x.y/'onmouseover='z",
            "https://x.y/a>b",
        ];
        for source in sources {
            for text in [
                render_str(&format!("[x]({source})")),
                render_str(&format!("[{source}](https://x.y)")),
            ] {
                check_anchors(&text);
            }
        }
    }
}
