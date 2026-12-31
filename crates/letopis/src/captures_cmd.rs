//! `letopis captures`: the saved messages the queue never got to. The
//! listing is a pure function of the captures; the queueing is the engine's
//! [`letopis_hub::Hub`]'s intake, tested in the engine.

use clap::Subcommand;
use letopis_core::capture::Capture;
use letopis_core::item::Sensitivity;
use letopis_core::ports::CaptureRepo;
use letopis_hub::Hub;

/// What `letopis captures` can do.
#[derive(Debug, Subcommand)]
pub enum CapturesAction {
    /// List the saved messages that were never processed — pending, not
    /// imported, and no job ever seen with their key. Changes nothing; with
    /// `--queue`, queue their normal job (same key, so twice is once). An old
    /// message is then filed with the time it was said, like any late message,
    /// and that filing is logged and undoable as always.
    Unprocessed {
        /// Queue the listed captures' jobs instead of only listing them.
        #[arg(long)]
        queue: bool,
    },
}

#[allow(
    clippy::print_stdout,
    reason = "the CLI prints its results on stdout; that is its job"
)]
/// Runs one `captures` action against the hub: lists the left-behind captures,
/// and with `--queue` queues their jobs through the engine's intake.
pub async fn run(hub: &Hub, action: CapturesAction) -> anyhow::Result<()> {
    match action {
        CapturesAction::Unprocessed { queue } => {
            let captures = hub.store.unprocessed_captures(u32::MAX).await?;
            print!("{}", unprocessed_text(&captures));
            // Nothing left behind: only the empty line prints, `--queue` or not —
            // there is nothing to queue.
            if queue && !captures.is_empty() {
                let queued = hub.intake.queue_unprocessed(hub.deps.clock.now()).await?;
                print!("{}", queued_text(queued));
            }
        }
    }
    Ok(())
}

/// The listing: one line per capture — its id, when it was said, its source and
/// its text cut to 60 characters — or a note when there is none. A sensitive
/// capture's text stays out; a capture with no text says so. Listing writes
/// nothing.
pub(crate) fn unprocessed_text(captures: &[Capture]) -> String {
    if captures.is_empty() {
        return "no saved messages were left behind\n".to_string();
    }
    let mut out = String::new();
    for capture in captures {
        out.push_str(&unprocessed_line(capture));
        out.push('\n');
    }
    out
}

/// The `--queue` result: how many jobs went in, and that the filings come with
/// the times the messages were said — not that they are filed already. Singular
/// at one.
pub(crate) fn queued_text(queued: u32) -> String {
    if queued == 1 {
        "queued 1 message; it will be filed with the time it was said\n".to_string()
    } else {
        format!("queued {queued} messages; they will be filed with the time they were said\n")
    }
}

/// One listing line: the whitespace-collapsed text keeps it one line, and the
/// cut shows the first 60 characters of it.
fn unprocessed_line(capture: &Capture) -> String {
    let text = if capture.input.sensitivity == Sensitivity::Sensitive {
        "(sensitive)".to_string()
    } else {
        let joined = capture
            .input
            .raw_text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        // Control characters (ESC, BEL, DEL, …) must not reach the terminal and
        // must not use up the 60: dropped after the collapse, before the cut,
        // so the printable remainders still show.
        let cleaned: String = joined.chars().filter(|c| !c.is_control()).collect();
        let cut: String = cleaned.chars().take(60).collect();
        if cut.is_empty() {
            "(no text)".to_string()
        } else {
            cut
        }
    };
    format!(
        "{} · {} · {:?} · {}",
        capture.id, capture.input.said_at, capture.input.source, text
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use letopis_core::capture::{CaptureKind, CaptureSource, CaptureStatus, NewCapture};
    use letopis_core::ids::CaptureId;

    /// A capture said at `said_at` with `text` and `sensitivity`.
    fn capture(text: &str, sensitivity: Sensitivity) -> Capture {
        Capture {
            id: CaptureId::new(),
            input: NewCapture {
                source: CaptureSource::Discord,
                kind: CaptureKind::Text,
                raw_text: text.to_string(),
                files: Vec::new(),
                said_at: "2026-12-08T09:00:00Z".parse().unwrap(),
                channel: Some("dm".to_string()),
                imported_from: None,
                sensitivity,
            },
            enrichment: Default::default(),
            status: CaptureStatus::Pending,
            error: None,
            saved_at: "2026-12-08T09:00:01Z".parse().unwrap(),
            processed_at: None,
        }
    }

    /// The listing shows the text cut to its first 60 characters — Cyrillic, so
    /// a cut by bytes fails — one line per capture, and says so when there is
    /// none.
    #[test]
    fn the_listing_cuts_the_text_to_60_characters() {
        assert_eq!(
            unprocessed_text(&[]),
            "no saved messages were left behind\n"
        );
        let long = "я".repeat(80);
        let text = unprocessed_text(&[capture(&long, Sensitivity::Normal)]);
        assert!(text.contains(&"я".repeat(60)), "{text}");
        assert!(!text.contains(&"я".repeat(61)), "{text}");
        assert!(
            unprocessed_text(&[capture("  multi\n  line  ", Sensitivity::Normal)])
                .contains("multi line"),
            "whitespace collapses so a line stays one line"
        );
    }

    /// Control characters (an ANSI colour code, a bell) never reach the terminal
    /// and do not use up the 60: dropped after the collapse, before the cut, so
    /// the printable remainders still show.
    #[test]
    fn control_characters_never_reach_the_listing() {
        let text = unprocessed_text(&[capture("a\x1b[31mb\x07", Sensitivity::Normal)]);
        // The listing ends the line with one newline, which is not part of the
        // capture's text: the line itself carries no control character.
        let line = text
            .strip_suffix('\n')
            .expect("the listing ends the line with a newline");
        assert!(
            !line.chars().any(char::is_control),
            "no control character in the line: {line:?}"
        );
        assert!(line.contains("a[31mb"), "{line}");
    }

    /// The `--queue` line says what was queued and that the filings come with the
    /// times the messages were said — not that they are filed already; singular
    /// at one.
    #[test]
    fn the_queued_line_is_not_already_filed_and_singular_at_one() {
        assert_eq!(
            queued_text(1),
            "queued 1 message; it will be filed with the time it was said\n"
        );
        assert_eq!(
            queued_text(2),
            "queued 2 messages; they will be filed with the time they were said\n"
        );
    }

    /// A sensitive capture's text stays out of the listing; a capture with no
    /// text says so.
    #[test]
    fn a_sensitive_capture_shows_no_text() {
        let text = unprocessed_text(&[capture("secret medicine", Sensitivity::Sensitive)]);
        assert!(!text.contains("secret"), "{text}");
        assert!(text.contains("(sensitive)"), "{text}");
        assert!(
            unprocessed_text(&[capture("", Sensitivity::Normal)]).contains("(no text)"),
            "a bare voice note says it has no text"
        );
    }

    /// `letopis captures unprocessed` parses with and without `--queue`.
    #[test]
    fn captures_unprocessed_parses_with_and_without_queue() {
        let cli =
            crate::Cli::try_parse_from(["letopis", "captures", "unprocessed"]).expect("parses");
        assert!(matches!(
            cli.command,
            crate::Command::Captures {
                action: CapturesAction::Unprocessed { queue: false }
            }
        ));
        let cli = crate::Cli::try_parse_from(["letopis", "captures", "unprocessed", "--queue"])
            .expect("parses");
        assert!(matches!(
            cli.command,
            crate::Command::Captures {
                action: CapturesAction::Unprocessed { queue: true }
            }
        ));
    }
}
