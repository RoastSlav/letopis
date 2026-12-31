//! The answer step's model output (rule R13): the JSON shape the `chat` role answers
//! with — a tool call or the final answer — parsed once at the boundary. The model
//! refers to images only by their numbers (rule R12); code maps them back.

use letopis_core::chat::{AnswerLine, LineKind};
use serde::Deserialize;
use serde_json::Value;

/// Longest answer kept: Discord's limit is 2000, with room for formatting (rule R13).
const ANSWER_CAP: usize = 1900;

/// What the model replied with: a tool call or the final answer.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    /// Call this tool with these arguments.
    Tool {
        /// The registered tool's name.
        name: String,
        /// The arguments, as a JSON object.
        args: Value,
    },
    /// The final answer, with the numbers of the images to attach and whether the model
    /// found what the question asked for: `found: false` asks the engine
    /// for one wider pass before the answer stands.
    Answer {
        /// The answer text.
        text: String,
        /// The image numbers from IMAGES YOU CAN SHOW, in the order given.
        show: Vec<usize>,
        /// Whether the shown knowledge and tool results actually held the answer; true
        /// unless the reply says `"found": false`.
        found: bool,
        /// The numbers of the knowledge items the answer is about:
        /// recorded with the turn, so a later "what do you mean?" can be answered.
        about: Vec<usize>,
    },
}

/// The raw JSON shape, parsed leniently: exactly one of "tool" or "answer".
#[derive(Debug, Deserialize)]
struct RawReply {
    /// The tool to call, when this is a tool call.
    tool: Option<String>,
    /// Its arguments.
    args: Option<Value>,
    /// The answer text, when this is the final answer.
    answer: Option<String>,
    /// The image numbers to attach, when this is the final answer.
    show: Option<Vec<Value>>,
    /// The `found` flag, when this is the final answer: absent or true means the model
    /// found what the question asked for.
    found: Option<bool>,
    /// The item numbers the answer is about, when this is the final answer.
    about: Option<Vec<Value>>,
}

/// Parses the model's reply into a [`Reply`], tolerating code fences or a sentence
/// around the JSON (rule R13: the reply is data, parsed once and validated). The shared
/// lenient parse ([`crate::reply_json::parse_json_lenient`]) does the parsing, so the
/// error reported may be the brace slice's own.
///
/// # Errors
///
/// A message saying what was wrong, for the repair attempt.
pub fn parse_reply(text: &str) -> Result<Reply, String> {
    let raw: RawReply = crate::reply_json::parse_json_lenient(text)
        .map_err(|e| format!("the reply is not valid JSON: {e}"))?;
    match (raw.tool, raw.answer) {
        (Some(name), None) => {
            let name = name.trim();
            if name.is_empty() {
                return Err("\"tool\" must not be empty".to_string());
            }
            let args = raw
                .args
                .unwrap_or_else(|| Value::Object(Default::default()));
            if !args.is_object() {
                return Err("\"args\" must be a JSON object".to_string());
            }
            Ok(Reply::Tool {
                name: name.to_string(),
                args,
            })
        }
        (None, Some(answer)) => {
            let text = answer.trim();
            if text.is_empty() {
                return Err("\"answer\" must not be empty".to_string());
            }
            let mut show = Vec::new();
            if let Some(numbers) = &raw.show {
                for number in numbers {
                    let whole = number
                        .as_u64()
                        .ok_or("\"show\" must list whole image numbers")?;
                    let n = usize::try_from(whole)
                        .map_err(|_| "\"show\" must list whole image numbers")?;
                    show.push(n);
                }
            }
            let mut about = Vec::new();
            if let Some(numbers) = &raw.about {
                for number in numbers {
                    let whole = number
                        .as_u64()
                        .ok_or("\"about\" must list whole item numbers")?;
                    let n = usize::try_from(whole)
                        .map_err(|_| "\"about\" must list whole item numbers")?;
                    about.push(n);
                }
            }
            Ok(Reply::Answer {
                text: text.to_string(),
                show,
                found: raw.found.unwrap_or(true),
                about,
            })
        }
        _ => Err("the reply must have \"tool\" or \"answer\", not both or neither".to_string()),
    }
}

/// The reply text as an answer: JSON fences stripped (the fallback when the reply is
/// not valid JSON twice).
#[must_use]
pub fn raw_answer(text: &str) -> String {
    let trimmed = text.trim();
    crate::reply_json::strip_fences(trimmed)
        .unwrap_or(trimmed)
        .to_string()
}

/// The answer cut to [`ANSWER_CAP`] characters, char-safe, at the last line break or
/// space before the limit so the cut never lands mid-word, with "…" added when it was
/// cut (rule R13).
#[must_use]
pub fn cap_answer(text: &str) -> String {
    cut_to(text, ANSWER_CAP)
}

/// Cuts `text` to at most `cap` characters, char-safe, at the last line break or space
/// before the cap so the cut never lands mid-word, with "…" added when it was cut. The
/// check question uses the same cut: its cap runs before the URL filter, so a URL cut in
/// the middle is removed by the filter instead of standing as a fragment of a URL that
/// was never shown.
#[must_use]
pub fn cut_to(text: &str, cap: usize) -> String {
    if text.chars().count() <= cap {
        return text.to_string();
    }
    // Room for the ellipsis, then back up to the last line break or space.
    let head: String = text.chars().take(cap - 1).collect();
    let cut = head.rfind(['\n', ' ']).unwrap_or(head.len());
    let mut out = head[..cut].trim_end().to_string();
    out.push('…');
    out
}

/// The answer text with every URL that was not shown removed (rule R12: the model never
/// names a URL it wasn't shown). The places come from [`crate::links::url_spans`],
/// walked once in order: a span whose text was not shown is removed at its place, a
/// span that was shown always stays whole. When a shown URL is followed directly (no
/// whitespace) by a tail that holds anything besides closing brackets, quotes, `*`, `>`
/// and trailing punctuation, up to the next whitespace, one space goes after the URL, so
/// no reader or client can join the tail to it; the `](…` of a markdown link gets the
/// space too, and the link still works.
#[must_use]
pub fn keep_shown_urls(text: &str, shown: &[String]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    for span in crate::links::url_spans(text) {
        let url = &text[span.start..span.end];
        out.push_str(&text[from..span.start]);
        from = span.end;
        if !shown.contains(&url.to_string()) {
            continue; // Not shown: removed at its place.
        }
        // Shown: it stays whole.
        out.push_str(url);
        // A tail that holds anything besides closing brackets, quotes, `*`, `>` and
        // trailing punctuation gets one space after the URL, so it cannot be joined
        // to it — the markdown link's `](…` too.
        let tail = &text[span.end..];
        let tail = &tail[..tail.find(char::is_whitespace).unwrap_or(tail.len())];
        if tail.chars().any(|c| {
            !matches!(c, ')' | ']' | '}' | '"' | '\'' | '`' | '*' | '>')
                && !matches!(c, '.' | ',' | ';' | ':' | '!' | '?')
        }) {
            out.push(' ');
        }
    }
    out.push_str(&text[from..]);
    out
}

/// The answer text split into its tagged lines: every line that starts
/// with a `stored:` / `estimate:` / `idea:` tag becomes a typed line with the tag
/// stripped; untagged lines are stored lines. The clean text — what the turn stores and
/// every channel shows — says what each line is, without the raw tags: an estimate reads
/// as a guess ("~… (guess)"), an idea keeps its label, so a
/// later conversation never shows a guess as fact. The typed lines stay tag-free for
/// the adapters that render them (Discord: "~… (guess)" and "💡 …").
#[must_use]
pub fn split_tagged(text: &str) -> (String, Vec<AnswerLine>) {
    let mut lines: Vec<AnswerLine> = Vec::new();
    for line in text.lines() {
        let (kind, body) = LineKind::parse_tag(line).unwrap_or((LineKind::Stored, line));
        lines.push(AnswerLine {
            kind,
            text: body.to_string(),
        });
    }
    let clean: Vec<String> = lines
        .iter()
        .map(|line| match line.kind {
            LineKind::Stored => line.text.clone(),
            LineKind::Estimate => format!("~{} (guess)", line.text),
            LineKind::Idea => format!("idea: {}", line.text),
        })
        .collect();
    (clean.join("\n"), lines)
}

/// Removes stray bracketed citation markers like `[1]` that the model
/// sometimes leaks into the answer text, keeping the text around them (a
/// structural pattern: `[` digits `]`). A single space before the marker is
/// removed too, so "…unchanged. [1]" becomes "…unchanged." When the marker
/// starts a line, a single space after it is removed instead. Markers inside
/// backticks/fenced code or followed by `(` (markdown links) are left alone.
#[must_use]
pub fn strip_citation_markers(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    let mut inline_code = false;
    let mut fenced = false;
    while i < chars.len() {
        // Fenced code block toggle: ``` at start of a line.
        if !inline_code && starts_fence(&chars, i) {
            fenced = !fenced;
            out.push(chars[i]);
            out.push(chars[i + 1]);
            out.push(chars[i + 2]);
            i += 3;
            continue;
        }
        // Inline code toggle (single backtick), not inside fenced block.
        if !fenced && chars[i] == '`' {
            inline_code = !inline_code;
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if !inline_code && !fenced && chars[i] == '[' {
            let mut j = i + 1;
            let mut has_digit = false;
            while j < chars.len() && chars[j].is_ascii_digit() {
                has_digit = true;
                j += 1;
            }
            // A bracketed number list: [1, 2, 3] or [1,2].
            while has_digit && j < chars.len() {
                let mut k = j;
                while k < chars.len() && chars[k] == ' ' {
                    k += 1;
                }
                if k < chars.len() && chars[k] == ',' {
                    k += 1;
                    while k < chars.len() && chars[k] == ' ' {
                        k += 1;
                    }
                    let digit_start = k;
                    while k < chars.len() && chars[k].is_ascii_digit() {
                        k += 1;
                    }
                    if k > digit_start {
                        j = k;
                        continue;
                    }
                }
                break;
            }
            if has_digit && j < chars.len() && chars[j] == ']' {
                // A markdown link `[2](...)` is not a citation marker.
                let followed_by_paren = j + 1 < chars.len() && chars[j + 1] == '(';
                if !followed_by_paren {
                    let at_line_start = out.is_empty() || out.ends_with('\n');
                    if at_line_start {
                        // Drop one space after the marker: "\n[1] foo" -> "\nfoo".
                        i = j + 1;
                        if i < chars.len() && chars[i] == ' ' {
                            i += 1;
                        }
                        continue;
                    }
                    // Drop one space before the marker: "word [1]" -> "word".
                    if out.ends_with(' ') {
                        out.pop();
                    }
                    i = j + 1;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn starts_fence(chars: &[char], i: usize) -> bool {
    i + 2 < chars.len()
        && chars[i] == '`'
        && chars[i + 1] == '`'
        && chars[i + 2] == '`'
        && (i == 0 || chars[i - 1] == '\n')
}

#[cfg(test)]
mod tests {
    use super::{keep_shown_urls, parse_reply, strip_citation_markers};

    /// A bad object inside a sentence reports its own error, not the sentence's: the
    /// shared lenient parse tries the brace slice and keeps the slice's error.
    #[test]
    fn a_bad_object_inside_a_sentence_reports_its_own_error() {
        let err = parse_reply("note {\"answer\": 1}").unwrap_err();
        assert!(err.contains("invalid type"), "{err}");
    }

    /// A shown URL does not let a variant of it through: the variant was not
    /// shown, so it is removed at its own place.
    #[test]
    fn a_shown_url_does_not_let_a_variant_through() {
        let shown = vec!["https://example.org/p?x[1]=good".to_string()];
        assert_eq!(
            keep_shown_urls("see https://example.org/p?x[1]=evil", &shown),
            "see "
        );
    }

    /// An answer carrying a bare scheme keeps its shown links whole: the bare
    /// scheme is not a URL, so nothing is removed from the shown one.
    #[test]
    fn an_answer_with_a_bare_scheme_keeps_its_shown_links_whole() {
        let shown = vec!["https://example.org/p".to_string()];
        let text = "see https://... and https://example.org/p";
        assert_eq!(keep_shown_urls(text, &shown), text);
    }

    /// A removed URL that begins a shown one is cut at its own place, leaving
    /// the shown one whole.
    #[test]
    fn a_removed_url_that_begins_a_shown_one_does_not_damage_it() {
        let shown = vec!["https://example.org/p?x[1]=good".to_string()];
        assert_eq!(
            keep_shown_urls(
                "see https://example.org/p?x[1]=good and https://example.org/p?x[1] alone",
                &shown
            ),
            "see https://example.org/p?x[1]=good and  alone"
        );
    }

    /// A cut never runs on: only the URL itself is removed, the tail stands.
    #[test]
    fn a_cut_never_runs_on() {
        let shown = vec!["https://example.org/other".to_string()];
        assert_eq!(
            keep_shown_urls(
                "see https://example.org/x)?y=1 and https://example.org/other",
                &shown
            ),
            "see )?y=1 and https://example.org/other"
        );
    }

    /// A B A with nothing shown: none of them is left.
    #[test]
    fn a_b_a_with_nothing_shown_leaves_none() {
        let a = "https://a.example/x";
        let b = "https://b.example/y";
        let text = format!("{a} and {b} and {a}");
        assert_eq!(keep_shown_urls(&text, &[]), " and  and ");
    }

    /// An unshown URL between two shown ones: it is removed at its place, the two
    /// shown ones stay whole.
    #[test]
    fn an_unshown_url_between_two_shown_ones_is_removed_at_its_place() {
        let a = "https://a.example/x";
        let b = "https://b.example/y";
        let c = "https://c.example/z";
        let text = format!("{a} {b} {c}");
        assert_eq!(
            keep_shown_urls(&text, &[a.to_string(), c.to_string()]),
            format!("{a}  {c}")
        );
    }

    /// The nested address: the shown one — outer and inner alike, it is one span —
    /// stays whole; with nothing shown it is removed at its place, nothing cut out
    /// of it alone.
    #[test]
    fn the_nested_address_stays_whole_when_shown() {
        let nested = "https://outer.example/p/https://inner.example/x";
        assert_eq!(
            keep_shown_urls(&format!("see {nested} now"), &[nested.to_string()]),
            format!("see {nested} now")
        );
        assert_eq!(
            keep_shown_urls(&format!("see {nested} now"), &[]),
            "see  now"
        );
    }

    /// A question with a shown URL is unchanged: the tails `)?` and `"?` hold
    /// nothing besides closing brackets, quotes and trailing punctuation.
    #[test]
    fn a_question_with_a_shown_url_is_unchanged() {
        let u = "https://shop.example/x";
        let shown = vec![u.to_string()];
        assert_eq!(
            keep_shown_urls(&format!("Is it this page ({u})?"), &shown),
            format!("Is it this page ({u})?")
        );
        assert_eq!(
            keep_shown_urls(&format!("\"{u}\"?"), &shown),
            format!("\"{u}\"?")
        );
    }

    /// A shown URL followed directly by a tail that holds anything besides closing
    /// brackets, quotes and trailing punctuation: the URL stays whole and one space
    /// follows it, so the tail cannot be joined to it.
    #[test]
    fn a_tail_after_a_shown_url_gets_a_space() {
        let u = "https://bank.example";
        for tail in [
            ")@evil.example",
            "'@evil.example",
            "))?leak=1",
            ")#x",
            ").evil.example",
            "\\@evil.example",
            "<x",
            ")тут",
        ] {
            let text = format!("{u}{tail}");
            assert_eq!(
                keep_shown_urls(&text, &[u.to_string()]),
                format!("{u} {tail}"),
                "tail {tail:?}"
            );
        }
    }

    /// A shown URL at the very end of the text: nothing follows, no space.
    #[test]
    fn a_shown_url_at_the_very_end_stays_whole() {
        let u = "https://bank.example";
        let text = format!("see {u}");
        assert_eq!(keep_shown_urls(&text, &[u.to_string()]), text);
    }

    /// The markdown link: both parts shown — the `](…` tail gets the space and the
    /// link still works; the second not shown — it is removed at its place.
    #[test]
    fn the_markdown_link_keeps_working() {
        let a = "https://a.example/x";
        let b = "https://b.example/y";
        let text = format!("[{a}]({b})");
        assert_eq!(
            keep_shown_urls(&text, &[a.to_string(), b.to_string()]),
            format!("[{a} ]({b})")
        );
        assert_eq!(
            keep_shown_urls(&text, &[a.to_string()]),
            format!("[{a} ]()")
        );
    }

    /// Every harmless tail character: a shown URL followed by one of them stays
    /// exactly as it is — no space, nothing joined. The bold and angle-bracket forms
    /// (`**u**`, `*u*.` and `<u>`) stay exactly as they are too.
    #[test]
    fn every_harmless_tail_char_keeps_the_url_whole() {
        let u = "https://shown/x";
        for tail in [
            ')', ']', '}', '"', '\'', '`', '*', '>', '.', ',', ';', ':', '!', '?',
        ] {
            let text = format!("{u}{tail}");
            assert_eq!(
                keep_shown_urls(&text, &[u.to_string()]),
                text,
                "tail {tail:?}"
            );
        }
        for text in [format!("**{u}**"), format!("*{u}*."), format!("<{u}>")] {
            assert_eq!(keep_shown_urls(&text, &[u.to_string()]), text);
        }
    }

    /// A tail that can be joined to the URL — `>@evil.example` and
    /// `**@evil.example`: the URL stays whole and one space follows, so the tail
    /// cannot be joined to it.
    #[test]
    fn a_joinable_tail_gets_a_space() {
        let u = "https://bank.example";
        for tail in [">@evil.example", "**@evil.example"] {
            let text = format!("{u}{tail}");
            assert_eq!(
                keep_shown_urls(&text, &[u.to_string()]),
                format!("{u} {tail}"),
                "tail {tail:?}"
            );
        }
    }

    /// `u*@evil.example` is one URL — the single `*` is part of it — and it was not
    /// shown, so it is removed at its place.
    #[test]
    fn a_url_with_a_single_star_is_removed_when_not_shown() {
        let whole = "https://shown/x*@evil.example";
        assert_eq!(
            keep_shown_urls(
                &format!("see {whole} now"),
                &["https://shown/x".to_string()]
            ),
            "see  now"
        );
    }

    /// A stray citation marker the model leaked is removed, keeping the text.
    #[test]
    fn a_stray_citation_marker_is_removed() {
        assert_eq!(strip_citation_markers("…unchanged. [1]"), "…unchanged.");
    }

    /// A bracketed number list marker is removed like a single marker.
    #[test]
    fn a_bracketed_number_list_marker_is_removed() {
        assert_eq!(
            strip_citation_markers("…afterward. [1, 2, 3, 4, 7, 9]"),
            "…afterward."
        );
        assert_eq!(strip_citation_markers("ok [1,2]"), "ok");
    }

    /// Inline code is not a citation marker.
    #[test]
    fn inline_code_is_left_alone() {
        assert_eq!(strip_citation_markers("`arr[0]`"), "`arr[0]`");
    }

    /// A markdown link is not a citation marker.
    #[test]
    fn markdown_link_is_left_alone() {
        assert_eq!(strip_citation_markers("[2](https://x)"), "[2](https://x)");
    }

    /// A marker at the start of a line does not leave a leading space.
    #[test]
    fn marker_at_line_start_keeps_no_leading_space() {
        assert_eq!(strip_citation_markers("\n[1] foo"), "\nfoo");
    }
}
