//! The receipt builder, pure.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use jiff::Timestamp;
use letopis_core::capture::{Capture, CaptureStatus, Enrichment, NewCapture};
use letopis_core::change::AppliedRun;
use letopis_core::ids::{CaptureId, RunId};
use letopis_core::item::ItemKind;
use letopis_engine::filing::{Intent, MetWaiting, Summary};
use letopis_engine::quick_pass::FilingOutcome;
use letopis_engine::receipt::{self, CreatedNote};
use letopis_testkit::fixtures;
use letopis_testkit::fixtures::sofia;

/// A capture said at `said_at`, with an optional transcript and channel.
fn make_capture(said_at: Timestamp, transcript: Option<&str>, channel: Option<&str>) -> Capture {
    let mut input: NewCapture = fixtures::text_capture("remind me to call Ivan", said_at);
    input.channel = channel.map(str::to_string);
    Capture {
        id: CaptureId::new(),
        input,
        enrichment: Enrichment {
            transcript: transcript.map(str::to_string),
            ..Enrichment::default()
        },
        status: CaptureStatus::Filed,
        error: None,
        saved_at: said_at,
        processed_at: Some(said_at),
    }
}

/// An outcome with one applied run and nothing learned.
fn outcome(run: bool) -> FilingOutcome {
    FilingOutcome {
        run: run.then(|| AppliedRun {
            run: RunId::new(),
            changes: Vec::new(),
        }),
        summary: Summary::default(),
        learned: Vec::new(),
        word_fixes: Vec::new(),
        word_fix_counts: Vec::new(),
    }
}

/// Every line of a receipt — a created task with a due date and a person, an
/// update, a close, a learned preference and a word fix.
#[test]
fn a_receipt_with_every_line() {
    let now = fixtures::ts("2026-12-08T10:00:00Z");
    let capture = make_capture(now, None, Some("dm"));
    let outcome = FilingOutcome {
        run: Some(AppliedRun {
            run: RunId::new(),
            changes: Vec::new(),
        }),
        summary: Summary {
            intent: Intent::Capture,
            updated: vec!["Teeth".to_string()],
            closed: vec!["Flossing → done".to_string()],
            ..Summary::default()
        },
        learned: vec!["Keep receipts in the car glovebox".to_string()],
        word_fixes: vec![("kubernetis".to_string(), "Kubernetes".to_string())],
        word_fix_counts: Vec::new(),
    };
    let created = vec![CreatedNote {
        kind: ItemKind::Task,
        title: "Call Ivan".to_string(),
        due: Some("2026-12-11".parse().unwrap()),
        due_time: Some("10:00".parse().unwrap()),
        person: Some("Ivan".to_string()),
        project: None,
        sensitive: false,
    }];

    let text = receipt::receipt_text(&capture, &outcome, &created, now, &sofia());

    assert!(
        text.contains("+ task **Call Ivan** · Fri 11 Dec 10:00 · for Ivan"),
        "the created line shows the time of day, got:\n{text}"
    );
    insta::assert_snapshot!(text);
}

/// A lock marks what the filing made sensitive, on a created line and on an updated one;
/// a Normal item's line has none.
#[test]
fn a_lock_marks_what_the_filing_made_sensitive() {
    let now = fixtures::ts("2026-12-08T10:00:00Z");
    let capture = make_capture(now, None, Some("dm"));
    let outcome = FilingOutcome {
        run: Some(AppliedRun {
            run: RunId::new(),
            changes: Vec::new(),
        }),
        summary: Summary {
            intent: Intent::Capture,
            updated: vec!["Teeth".to_string(), "Bike".to_string()],
            raised: vec!["Teeth".to_string()],
            ..Summary::default()
        },
        learned: Vec::new(),
        word_fixes: Vec::new(),
        word_fix_counts: Vec::new(),
    };
    let mut secret = CreatedNote::new(ItemKind::Note, "Blood pressure");
    secret.sensitive = true;
    let plain = CreatedNote::new(ItemKind::Note, "Bike tyres");

    let text = receipt::receipt_text(&capture, &outcome, &[secret, plain], now, &sofia());

    assert!(text.contains("+ note **Blood pressure** 🔒"), "{text}");
    assert!(text.contains("+ note **Bike tyres**\n"), "{text}");
    assert!(!text.contains("Bike tyres** 🔒"), "{text}");
    assert!(text.contains("~ updated **Teeth** 🔒"), "{text}");
    assert!(
        text.contains("~ updated **Bike**\n") || text.ends_with("~ updated **Bike**"),
        "{text}"
    );
}

/// A voice capture shows the `heard:` line first.
#[test]
fn a_voice_capture_shows_heard_first() {
    let now = fixtures::ts("2026-12-08T10:00:00Z");
    let capture = make_capture(now, Some("call ivan about the bike"), Some("dm"));
    let outcome = outcome(true);

    let text = receipt::receipt_text(&capture, &outcome, &[], now, &sofia());

    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("> call ivan about the bike"));
}

/// Processed 10 minutes late → `from earlier (HH:MM)` in Europe/Sofia time;
/// processed within 2 minutes → no such line.
#[test]
fn a_late_capture_says_from_earlier() {
    let said = fixtures::ts("2026-12-08T10:00:00Z");
    let ten_minutes_later = fixtures::ts("2026-12-08T10:10:00Z");
    let two_minutes_later = fixtures::ts("2026-12-08T10:02:00Z");
    let capture = make_capture(said, None, Some("dm"));
    let outcome = outcome(true);

    let late = receipt::receipt_text(&capture, &outcome, &[], ten_minutes_later, &sofia());
    assert!(
        late.contains("from earlier (12:00)"),
        "10:00 UTC is 12:00 in Sofia: {late}"
    );

    let fresh = receipt::receipt_text(&capture, &outcome, &[], two_minutes_later, &sofia());
    assert!(!fresh.contains("from earlier"), "{fresh}");
}

/// The filing's warnings show as `⚠` lines — at most three, each
/// cut to 200 characters, after everything else.
#[test]
fn warnings_show_as_capped_lines() {
    let now = fixtures::ts("2026-12-08T10:00:00Z");
    let capture = make_capture(now, None, Some("dm"));
    let outcome = FilingOutcome {
        run: Some(AppliedRun {
            run: RunId::new(),
            changes: Vec::new(),
        }),
        summary: Summary {
            warnings: vec![
                "dropped a link that was not in the message: https://bad.example/nope".to_string(),
                format!("second warning {}", "x".repeat(300)),
                "third warning".to_string(),
                "fourth warning".to_string(),
            ],
            ..Summary::default()
        },
        learned: Vec::new(),
        word_fixes: Vec::new(),
        word_fix_counts: Vec::new(),
    };

    let text = receipt::receipt_text(&capture, &outcome, &[], now, &sofia());
    let warning_lines: Vec<&str> = text.lines().filter(|l| l.starts_with('⚠')).collect();
    assert_eq!(warning_lines.len(), 3, "at most three warnings: {text}");
    assert!(
        warning_lines[0].contains("dropped a link"),
        "the first warning shows: {text}"
    );
    assert_eq!(
        warning_lines[1].chars().count(),
        202,
        "a long warning is cut to 200 characters after the `⚠ ` prefix"
    );
    assert!(
        !text.contains("fourth warning"),
        "the fourth warning is dropped: {text}"
    );
}

/// A met waiting-on condition shows as a ↺ line, cut to 200 characters.
#[test]
fn a_met_waiting_on_shows_a_came_back_line() {
    let now = fixtures::ts("2026-12-08T10:00:00Z");
    let capture = make_capture(now, None, Some("dm"));
    let mut outcome = outcome(true);
    outcome.summary.met = vec![MetWaiting {
        title: "New lens".to_string(),
        waiting_on: "money".to_string(),
    }];

    let text = receipt::receipt_text(&capture, &outcome, &[], now, &sofia());
    assert_eq!(text, "↺ **New lens** was waiting on money — still want it?");

    let long = FilingOutcome {
        run: Some(AppliedRun {
            run: RunId::new(),
            changes: Vec::new(),
        }),
        summary: Summary {
            met: vec![MetWaiting {
                title: "New lens".to_string(),
                waiting_on: "x".repeat(300),
            }],
            ..Summary::default()
        },
        learned: Vec::new(),
        word_fixes: Vec::new(),
        word_fix_counts: Vec::new(),
    };
    let text = receipt::receipt_text(&capture, &long, &[], now, &sofia());
    assert_eq!(
        text.chars().count(),
        200,
        "the line is cut to 200 characters: {text}"
    );
}

/// Chitchat with no changes → no receipt; a question with no changes → no receipt
/// (the answer is the reply); no channel → no receipt.
#[test]
fn nothing_changed_has_no_receipt() {
    let now = fixtures::ts("2026-12-08T10:00:00Z");
    let tz = sofia();

    let chitchat = FilingOutcome {
        summary: Summary {
            intent: Intent::Chitchat,
            ..Summary::default()
        },
        ..outcome(false)
    };
    let capture = make_capture(now, None, Some("dm"));
    assert!(
        receipt::receipt(&capture, &chitchat, &[], now, &tz).is_none(),
        "chitchat files nothing, so there is no receipt"
    );

    let question = FilingOutcome {
        summary: Summary {
            intent: Intent::Question,
            question: Some("what should I get Maria?".to_string()),
            ..Summary::default()
        },
        ..outcome(false)
    };
    assert!(
        receipt::receipt(&capture, &question, &[], now, &tz).is_none(),
        "a question's reply is the answer, not a receipt"
    );

    let with_run = outcome(true);
    let cli = make_capture(now, None, None);
    assert!(
        receipt::receipt(&cli, &with_run, &[], now, &tz).is_none(),
        "a CLI capture has no channel to send to"
    );
}

/// The live car receipt: a long transcript is a quote block cut at a word, then a blank
/// line, then the bold task line.
#[test]
fn a_long_transcript_is_a_quote_then_a_blank_line_then_the_bold_task() {
    let now = fixtures::ts("2026-12-08T10:00:00Z");
    let transcript = format!(
        "I have to get... So, somebody dented my van. {} They want me to take the front roofbar \
         and the mirror, the left one, off for the warranty photos and then put it all back.",
        "It is a long story about the parking lot and the other driver. ".repeat(9)
    );
    assert!(transcript.chars().count() > 600, "the transcript is long");
    let capture = make_capture(now, Some(&transcript), Some("dm"));
    let mut created = CreatedNote::new(
        ItemKind::Task,
        "Remove front roofbar and left mirror for warranty photos",
    );
    created.project = Some("The car".to_string());

    let text = receipt::receipt_text(&capture, &outcome(true), &[created], now, &sofia());

    let (quote, rest) = text
        .split_once("\n\n")
        .expect("a blank line after the quote");
    assert!(quote.lines().all(|l| l.starts_with("> ")), "{quote}");
    assert!(
        quote.ends_with('…'),
        "the cut quote ends with an ellipsis: {quote}"
    );
    let last_word = quote.trim_end_matches('…').rsplit(' ').next().unwrap();
    assert!(
        transcript.split(' ').any(|w| w == last_word),
        "the quote ends at a whole word, not mid-word: {last_word}"
    );
    assert_eq!(
        rest,
        "+ task **Remove front roofbar and left mirror for warranty photos** · in The car"
    );
}

/// A title with Markdown characters renders literally inside the bold.
#[test]
fn a_title_with_markdown_characters_is_escaped_in_the_bold() {
    let now = fixtures::ts("2026-12-08T10:00:00Z");
    let capture = make_capture(now, None, Some("dm"));
    let created = CreatedNote::new(ItemKind::Note, "snake_case *tips*");
    let text = receipt::receipt_text(&capture, &outcome(true), &[created], now, &sofia());
    assert_eq!(text, "+ note **snake\\_case \\*tips\\***");
}

/// A multi-line transcript: every line is quoted, then a blank line, then the body.
#[test]
fn a_multi_line_transcript_quotes_every_line() {
    let now = fixtures::ts("2026-12-08T10:00:00Z");
    let capture = make_capture(now, Some("first line\nсъс втори ред\nthird"), Some("dm"));
    let created = CreatedNote::new(ItemKind::Note, "Lines");
    let text = receipt::receipt_text(&capture, &outcome(true), &[created], now, &sofia());
    assert_eq!(
        text,
        "> first line\n> със втори ред\n> third\n\n+ note **Lines**"
    );
}
