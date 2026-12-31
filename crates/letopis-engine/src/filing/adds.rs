//! The `adds` verdict: the message adds a fact to a stored item and nothing it said
//! before stops being true. The engine appends the fact as its own line after the item's
//! value text — the stored body is never replaced (a `changes`
//! verdict could drop what a project already said).

use super::build::Builder;
use super::json::VerdictJson;
use super::verdicts::set_price;
use super::{BODY_CAP, Summary, body_has_line, text};
use crate::dream::summaries::{CLOSE_MARKER, OPEN_MARKER};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use letopis_core::change::{ChangeOp, ItemPatch};
use letopis_core::item::Item;

/// The body with `line` added as its own line, or `None` when the body already holds
/// that exact line (adding it twice changes nothing). The line goes after the item's
/// value text: after the summary block when the body has one, before the first
/// `earlier:` line when it has one, otherwise at the end. Every other byte of the body —
/// the summary block included — stays exactly as it was.
pub(crate) fn insert_line(body: &str, line: &str) -> Option<String> {
    let line = line.trim();
    if line.is_empty() || body_has_line(body, line) {
        return None;
    }
    if body.trim().is_empty() {
        return Some(line.to_string());
    }
    // Where the value text ends: the first earlier line, or the end of the body...
    let mut at = body.len();
    let mut offset = 0;
    for segment in body.split_inclusive('\n') {
        if segment.trim().starts_with("earlier:") {
            at = offset;
            break;
        }
        offset += segment.len();
    }
    // ...but never inside or before the summary block.
    if let Some(close) = body.find(CLOSE_MARKER)
        && body[..close].contains(OPEN_MARKER)
    {
        let after = close + CLOSE_MARKER.len();
        let line_end = body[after..]
            .find('\n')
            .map_or(body.len(), |i| after + i + 1);
        at = at.max(line_end);
    }
    let (head, tail) = body.split_at(at);
    let mut out = String::with_capacity(body.len() + line.len() + 2);
    out.push_str(head);
    if !head.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(line);
    if !tail.is_empty() {
        out.push('\n');
        out.push_str(tail);
    }
    Some(out)
}

/// `adds`: the verdict's details become one more line of the item's body; `url` and
/// `price` follow the `changes` rules. A message older than the item's last change
/// still adds its fact (nothing it says is overwritten), but sets no link or price.
#[allow(
    clippy::too_many_arguments,
    reason = "one argument per fact the verdict translation reads, plus the two accumulators"
)]
pub(super) fn adds(
    verdict: &VerdictJson,
    item: &Item,
    older_news: bool,
    stated: Timestamp,
    url: Option<String>,
    tz: &TimeZone,
    b: &mut Builder,
    summary: &mut Summary,
) {
    let mut patch = ItemPatch::default();
    let details = text(verdict.details.as_deref());
    if let Some(details) = &details {
        let line = crate::text::cut(details, BODY_CAP);
        patch.body = insert_line(&item.body, &line);
    }
    if !older_news {
        if let Some(price) = text(verdict.price.as_deref()) {
            let price_only = details.is_none();
            set_price(&mut patch, item, price, price_only, stated, tz);
        }
        if let Some(url) = url {
            patch.url = Some(Some(url));
        }
    }
    if patch.is_empty() {
        return;
    }
    b.push(ChangeOp::Update {
        id: item.id,
        patch,
        reason: "the message adds to it".to_string(),
    });
    summary.updated.push(item.title.clone());
}

#[cfg(test)]
mod tests {
    use super::insert_line;

    #[test]
    fn a_line_goes_at_the_end_of_a_plain_body() {
        assert_eq!(insert_line("one", "two").as_deref(), Some("one\ntwo"));
        assert_eq!(insert_line("", "two").as_deref(), Some("two"));
    }

    #[test]
    fn a_line_goes_before_the_first_earlier_line() {
        let body = "value\nearlier: a (2026-01-01)\nearlier: b (2026-01-02)";
        assert_eq!(
            insert_line(body, "new").as_deref(),
            Some("value\nnew\nearlier: a (2026-01-01)\nearlier: b (2026-01-02)")
        );
    }

    #[test]
    fn a_line_goes_after_a_lone_summary_block() {
        let block = "<!-- summary -->\nA summary.\n<!-- /summary -->";
        assert_eq!(insert_line(block, "new"), Some(format!("{block}\nnew")));
    }

    #[test]
    fn the_same_line_twice_changes_nothing() {
        assert_eq!(insert_line("one\ntwo", "two"), None);
        assert_eq!(insert_line("one", "  "), None);
    }
}
