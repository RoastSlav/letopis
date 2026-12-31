//! Building the summary refresh: the pure body-section builder — the summary
//! lives between the `<!-- summary -->` … `<!-- /summary -->` markers at the top of the
//! project's body, and the refresh replaces only that section, leaving the user's text
//! intact — and the apply the night runs: the refreshed body goes in right away as one
//! logged `Tidy` run, undoable as a whole. No card: project summaries refresh from
//! their items, and a card for a refresh only went stale
//! before the user answered.

use crate::deps::Deps;
use crate::dream::summaries::context::ProjectContext;
use crate::error::EngineError;
use jiff::Timestamp;
use letopis_core::change::{ChangeOp, ChangeSet, ItemPatch, RunKind};
use letopis_core::error::StoreError;

/// Longest an operation's reason may be (a short status line, R13).
const REASON_CAP: usize = 200;

/// The marker that opens the summary section in a project's body.
pub const OPEN_MARKER: &str = "<!-- summary -->";
/// The marker that closes the summary section in a project's body.
pub const CLOSE_MARKER: &str = "<!-- /summary -->";

/// Puts `summary` into `body` between the markers: the marked section is replaced when
/// the body has one, and a new section is inserted at the top when it has none. The
/// owner's text outside the markers stays exactly as it is.
///
/// The replacement window starts at the *last* open marker before the first close: an
/// owner text with a stray open marker — typed as text, or nested —
/// keeps its text, because the window starts at the real section's open. The new section
/// keeps the body's line ending (CRLF when the body uses it).
#[must_use]
pub fn with_summary(body: &str, summary: &str) -> String {
    // The body's line ending, kept in the new section.
    let nl = if body.contains("\r\n") { "\r\n" } else { "\n" };
    let section = format!("{OPEN_MARKER}{nl}{summary}{nl}{CLOSE_MARKER}");
    if let Some(close) = body.find(CLOSE_MARKER)
        && let Some(start) = body[..close].rfind(OPEN_MARKER)
    {
        // Replace the marked section in place; everything around it stays.
        let end = close + CLOSE_MARKER.len();
        let mut out = String::with_capacity(body.len() + section.len());
        out.push_str(&body[..start]);
        out.push_str(&section);
        out.push_str(&body[end..]);
        return out;
    }
    // No marked section: a new one at the top, then the user's text below it.
    if body.trim().is_empty() {
        section
    } else {
        format!("{section}{nl}{nl}{body}")
    }
}

/// What applying one project's refreshed summary ended in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The refreshed body went in as one logged `Tidy` run — undoable; the
    /// caller moves the project's summary watermark.
    Applied,
    /// The store refused the run — a vanished row, an invalid patch: logged, the
    /// project waits for its next change; the caller still moves the watermark.
    Dropped,
    /// The refresh was skipped this night — sensitive text would land in a looser
    /// project body, or the body moved while the model worked: logged; the
    /// caller still moves the watermark.
    Skipped,
}

/// What the night refreshed (the dream report's line).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BuildReport {
    /// Summaries applied — project bodies refreshed.
    pub refreshed: usize,
    /// Projects the store refused (vanished row, invalid patch).
    pub dropped: usize,
    /// Projects whose refresh was skipped (sensitivity, a moved body).
    pub skipped: usize,
}

impl BuildReport {
    /// The report line for the dream report: how many summaries the night refreshed,
    /// without a prefix — the morning's Overnight line joins it with the other parts.
    /// Nothing refreshed: the empty string, and the morning says nothing about them.
    #[must_use]
    pub fn detail(&self) -> String {
        match self.refreshed {
            0 => String::new(),
            1 => "refreshed 1 project summary".to_string(),
            many => format!("refreshed {many} project summaries"),
        }
    }
}

/// Applies one project's refreshed summary: the change is an `Update` of the project's
/// body with the summary between the markers (the user's text intact), applied right
/// away as one logged `Tidy` run — undoable as a whole, no card. The refresh comes
/// from the project's items; a card for it only went stale
/// before the user answered.
///
/// A store refusal — a vanished row, an invalid patch — reads as [`Outcome::Dropped`],
/// logged, not an error: the project waits for its next change. Sensitive text landing
/// in a looser project body is [`Outcome::Skipped`], and so is a body that moved
/// while the model worked — the user's edit stays, the refresh waits for the project's
/// next qualifying change.
///
/// # Errors
///
/// [`EngineError::Store`] with any other store failure.
pub async fn refresh(
    deps: &Deps,
    ctx: &ProjectContext,
    summary: &str,
    now: Timestamp,
) -> Result<Outcome, EngineError> {
    // the summary was built from text the request saw at the context's strictest
    // sensitivity; writing it into a body the store holds at a looser level would let
    // sensitive text out unasked. Skip the refresh — the caller still moves the
    // watermark, so the project is not retried nightly over the same change.
    if ctx.sensitivity.stricter(ctx.project.sensitivity) != ctx.project.sensitivity {
        tracing::info!(
            "summaries: sensitive text would land in a looser project body; the refresh is skipped"
        );
        return Ok(Outcome::Skipped);
    }
    // The body can move while the model works: re-read the project just before
    // applying, and skip when the user touched it — their edit stays.
    match deps.store.item(ctx.project.id).await? {
        None => {
            tracing::info!("summaries: the project is gone; the refresh is skipped");
            return Ok(Outcome::Skipped);
        }
        Some(fresh)
            if fresh.updated_at != ctx.project.updated_at || fresh.body != ctx.project.body =>
        {
            tracing::info!(
                "summaries: the body moved while the model worked; the refresh is skipped, the owner's edit stays"
            );
            return Ok(Outcome::Skipped);
        }
        Some(_) => {}
    }
    let body = with_summary(&ctx.project.body, summary);
    let change = ChangeSet {
        run: RunKind::Tidy,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: ctx.project.id,
            patch: ItemPatch {
                body: Some(body),
                ..ItemPatch::default()
            },
            reason: reason(summary),
        }],
        role: None,
        model: None,
    };
    match deps.store.apply(change, now).await {
        Ok(_) => Ok(Outcome::Applied),
        // The store refused: a confirmed project, a vanished row, an invalid
        // patch. The refresh is the night's work, not the user's — log it, and the
        // project waits for its next change.
        Err(e @ (StoreError::NotFound(_) | StoreError::Conflict(_) | StoreError::Invalid(_))) => {
            tracing::warn!(
                error = %e,
                "summaries: the store refused the refreshed summary; the project waits"
            );
            Ok(Outcome::Dropped)
        }
        Err(e) => Err(EngineError::Store(e)),
    }
}

/// The op's reason: the summary, cut char-safely to [`REASON_CAP`] (R13).
fn reason(summary: &str) -> String {
    crate::text::cut(summary, REASON_CAP)
}

#[cfg(test)]
mod tests {
    use super::{BuildReport, CLOSE_MARKER, OPEN_MARKER, reason, with_summary};

    /// The marked section around `summary`, as the builder writes it.
    fn section(summary: &str) -> String {
        format!("{OPEN_MARKER}\n{summary}\n{CLOSE_MARKER}")
    }

    #[test]
    fn an_empty_body_gets_the_section() {
        assert_eq!(
            with_summary("", "The car is at the garage."),
            section("The car is at the garage.")
        );
        // Whitespace-only counts as empty: no stray blank line below.
        assert_eq!(with_summary("  \n ", "ok"), section("ok"));
    }

    #[test]
    fn a_body_without_a_section_gets_one_at_the_top() {
        let out = with_summary("Owner's notes about the car.", "The car is at the garage.");
        assert_eq!(
            out,
            format!(
                "{}\n\nOwner's notes about the car.",
                section("The car is at the garage.")
            )
        );
    }

    #[test]
    fn an_existing_section_is_replaced_and_the_text_around_it_stays() {
        let body = format!(
            "Intro line.\n{}\n\nOwner's notes, untouched.",
            section("The old summary.")
        );
        let out = with_summary(&body, "The new summary.");
        assert_eq!(
            out,
            format!(
                "Intro line.\n{}\n\nOwner's notes, untouched.",
                section("The new summary.")
            )
        );
    }

    #[test]
    fn a_section_somewhere_else_is_replaced_in_place() {
        // The markers are not at the top (the user moved them): still replaced in place.
        let body = format!("Notes first.\n{}\nMore notes.", section("old"));
        let out = with_summary(&body, "new");
        assert_eq!(
            out,
            format!("Notes first.\n{}\nMore notes.", section("new"))
        );
    }

    #[test]
    fn a_second_summary_replaces_the_first() {
        let once = with_summary("", "First.");
        let twice = with_summary(&once, "Second.");
        assert_eq!(twice, section("Second."));
    }

    #[test]
    fn a_lone_close_marker_is_not_a_section() {
        // An owner text with a stray close marker: no open marker, so a new section goes
        // on top and the stray text stays as it is.
        let out = with_summary("Some text <!-- /summary --> more.", "new");
        assert_eq!(
            out,
            format!("{}\n\nSome text <!-- /summary --> more.", section("new"))
        );
    }

    /// A stray open marker in the user's text before the real section
    /// must not lose the text between them — the replacement starts at the *last* open
    /// marker before the first close.
    #[test]
    fn a_stray_open_marker_before_the_section_keeps_the_owner_text() {
        let body = format!(
            "I typed {} by mistake.\n{}\n\nOwner's notes.",
            OPEN_MARKER,
            section("The old summary.")
        );
        let out = with_summary(&body, "The new summary.");
        assert_eq!(
            out,
            format!(
                "I typed {} by mistake.\n{}\n\nOwner's notes.",
                OPEN_MARKER,
                section("The new summary.")
            ),
            "the stray marker and the text around it stay"
        );
    }

    /// Nested open markers — the replacement window starts at the last
    /// open before the first close, so the text before it stays.
    #[test]
    fn nested_open_markers_replace_from_the_last_one() {
        let body = format!(
            "Notes.\n{}\n{}\nInner.\n{}",
            OPEN_MARKER, OPEN_MARKER, CLOSE_MARKER
        );
        let out = with_summary(&body, "New.");
        assert_eq!(
            out,
            format!(
                "Notes.\n{}\n{}\nNew.\n{}",
                OPEN_MARKER, OPEN_MARKER, CLOSE_MARKER
            )
        );
    }

    /// A CRLF body keeps its line ending in the new section — both when
    /// a section is replaced and when one is inserted at the top.
    #[test]
    fn a_crlf_body_keeps_crlf_in_the_new_section() {
        let body = "Line one.\r\n<!-- summary -->\r\nOld.\r\n<!-- /summary -->\r\nNotes.";
        assert_eq!(
            with_summary(body, "New."),
            "Line one.\r\n<!-- summary -->\r\nNew.\r\n<!-- /summary -->\r\nNotes."
        );
        // No section yet: the one inserted at the top uses the body's ending too.
        assert_eq!(
            with_summary("Line one.\r\nNotes.", "New."),
            "<!-- summary -->\r\nNew.\r\n<!-- /summary -->\r\n\r\nLine one.\r\nNotes."
        );
    }

    /// The report line reads well for none, one and many — and says nothing for none.
    #[test]
    fn the_report_line_reads_well() {
        assert_eq!(BuildReport::default().detail(), "");
        assert_eq!(
            BuildReport {
                refreshed: 1,
                ..BuildReport::default()
            }
            .detail(),
            "refreshed 1 project summary"
        );
        assert_eq!(
            BuildReport {
                refreshed: 3,
                ..BuildReport::default()
            }
            .detail(),
            "refreshed 3 project summaries"
        );
    }

    /// The caps cut char-safely (R13).
    #[test]
    fn the_caps_cut_char_safely() {
        assert_eq!(crate::text::cut(&"x".repeat(301), 300).chars().count(), 300);
        let reason = reason(&"š".repeat(500));
        assert_eq!(
            reason.chars().count(),
            200,
            "the reason holds the short-line cap"
        );
    }
}
