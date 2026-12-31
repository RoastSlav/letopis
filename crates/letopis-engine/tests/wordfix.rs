//! Word fixes applied everywhere by code.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use letopis_core::capture::CaptureStatus;
use letopis_core::change::{RunKind, UndoTarget};
use letopis_core::item::ItemKind;
use letopis_core::model::Role;
use letopis_core::ports::{
    CaptureRepo, ChangeLogRead, Clock, ItemQuery, ItemRead, KnowledgeWrite, VocabularyRepo,
};
use letopis_core::prefs::VocabularyEntry;
use letopis_engine::quick_pass::QuickPass;
use letopis_engine::receipt;
use letopis_engine::wordfix::{WordFixReport, apply_word_fix};
use serde_json::json;

/// Two of three items contain "kubernetis" (different cases): both are rewritten in
/// one `WordFix` run, the third is untouched, and the run undoes cleanly.
#[tokio::test]
async fn two_items_are_fixed_in_one_run_and_undo_cleanly() {
    let tb = Testbed::new();
    let a = tb.seed(ItemKind::Note, "Kubernetis's rack").await;
    let b = tb
        .seed_with_body(ItemKind::Note, "Move the box", "next to Kubernetis")
        .await;
    let untouched = tb.seed(ItemKind::Note, "Unrelated note").await;

    let report = apply_word_fix(&tb.deps(), "kubernetis", "Kubernetes")
        .await
        .unwrap();

    assert_eq!(report.items, 2);
    assert_eq!(report.transcripts, 0);
    let run = report.run.expect("something changed, so a run was applied");
    assert_eq!(
        tb.store
            .recent_runs(Some(RunKind::WordFix), 10)
            .await
            .unwrap()
            .len(),
        1,
        "one WordFix run"
    );

    assert_eq!(
        tb.store.item(a).await.unwrap().unwrap().title,
        "Kubernetes's rack"
    );
    assert_eq!(
        tb.store.item(b).await.unwrap().unwrap().body,
        "next to Kubernetes"
    );
    assert_eq!(
        tb.store.item(untouched).await.unwrap().unwrap().title,
        "Unrelated note"
    );

    tb.store
        .undo(UndoTarget::Run(run), tb.clock.now())
        .await
        .unwrap();

    assert_eq!(
        tb.store.item(a).await.unwrap().unwrap().title,
        "Kubernetis's rack",
        "undo brings the old title back"
    );
    assert_eq!(
        tb.store.item(b).await.unwrap().unwrap().body,
        "next to Kubernetis",
        "undo brings the old body back"
    );
}

/// Whole words only — "kubernetiss" and "akubernetis" are not changed, so no run is applied.
#[tokio::test]
async fn whole_words_only() {
    let tb = Testbed::new();
    let plural = tb.seed(ItemKind::Note, "kubernetiss are a thing").await;
    let glued = tb
        .seed_with_body(ItemKind::Note, "A note", "akubernetis")
        .await;

    let report = apply_word_fix(&tb.deps(), "kubernetis", "Kubernetes")
        .await
        .unwrap();

    assert_eq!(report.items, 0);
    assert_eq!(report.run, None);
    assert_eq!(
        tb.store.item(plural).await.unwrap().unwrap().title,
        "kubernetiss are a thing"
    );
    assert_eq!(
        tb.store.item(glued).await.unwrap().unwrap().body,
        "akubernetis"
    );
}

/// A capture's transcript is fixed, and its raw text is not.
#[tokio::test]
async fn transcripts_are_fixed_but_raw_text_is_not() {
    let tb = Testbed::new();
    let id = tb
        .save_enriched_capture("a voice message about the rack")
        .await;
    tb.add_transcript(id, "meet Kubernetis at the rack").await;

    let report = apply_word_fix(&tb.deps(), "kubernetis", "Kubernetes")
        .await
        .unwrap();

    assert_eq!(report.transcripts, 1);
    assert_eq!(report.items, 0);
    assert_eq!(
        report.run, None,
        "transcript fixes are not a change-set run"
    );

    let capture = tb.load(id).await;
    assert_eq!(
        capture.enrichment.transcript.as_deref(),
        Some("meet Kubernetes at the rack")
    );
    assert_eq!(capture.input.raw_text, "a voice message about the rack");
}

/// The quick pass with a `word_fixes` answer stores the vocabulary, fixes the
/// items and transcripts, and the receipt counts the places.
#[tokio::test]
async fn the_quick_pass_stores_and_applies_word_fixes() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [], "preferences": [],
            "word_fixes": [{"heard": "kubernetis", "right": "Kubernetes"}]
        }),
    );
    let earlier = tb.save_enriched_capture("a voice message").await;
    tb.add_transcript(earlier, "meet Kubernetis at the rack")
        .await;
    let id = tb
        .save_enriched_capture("by the way it's Kubernetes, not Kubernetis")
        .await;
    tb.seed(ItemKind::Note, "Kubernetis's rack").await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    assert_eq!(
        outcome.word_fixes,
        vec![("kubernetis".to_string(), "Kubernetes".to_string())]
    );
    assert_eq!(
        outcome.word_fix_counts,
        vec![("kubernetis".to_string(), "Kubernetes".to_string(), 2)],
        "one item plus one transcript"
    );
    assert_eq!(
        tb.store.vocabulary().await.unwrap(),
        vec![VocabularyEntry {
            heard: "kubernetis".to_string(),
            right: "Kubernetes".to_string(),
        }]
    );
    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].title, "Kubernetes's rack");

    assert_eq!(
        tb.load(earlier).await.enrichment.transcript.as_deref(),
        Some("meet Kubernetes at the rack")
    );
    let capture = tb.load(id).await;
    assert_eq!(
        capture.input.raw_text, "by the way it's Kubernetes, not Kubernetis",
        "the raw text is never changed"
    );

    let text = receipt::receipt_text(
        &capture,
        &outcome,
        &[],
        tb.clock.now(),
        &tb.clock.time_zone(),
    );
    assert!(
        text.contains("fixed word: kubernetis → Kubernetes (2 places)"),
        "{text}"
    );
}

/// A word fix keeps an older capture's status: a `Checked` capture whose transcript
/// holds the heard word stays `Checked` when the fix rewrites its transcript. The
/// status is set **after** the transcript, so only a status-neutral `set_enrichment`
/// can leave it `Checked` — the old side effect would rewind it to `Enriched`.
#[tokio::test]
async fn a_word_fix_keeps_an_older_captures_status() {
    let tb = Testbed::new();
    let id = tb.save_enriched_capture("an old voice note").await;
    tb.add_transcript(id, "meet Kubernetis at the rack").await;
    tb.store
        .set_capture_status(
            id,
            CaptureStatus::Checked,
            None,
            "2026-12-09T09:00:00Z".parse().unwrap(),
        )
        .await
        .unwrap();

    let report = apply_word_fix(&tb.deps(), "kubernetis", "Kubernetes")
        .await
        .unwrap();

    assert_eq!(report.transcripts, 1);
    let capture = tb.load(id).await;
    assert_eq!(capture.status, CaptureStatus::Checked, "the status stays");
    assert_eq!(
        capture.enrichment.transcript.as_deref(),
        Some("meet Kubernetes at the rack"),
        "the transcript is fixed"
    );
}

/// The capture being filed stays `Filed` after its own word fix: the fix was heard
/// in an earlier transcript (the learn step requires it), and the capture's **own**
/// transcript holds the heard word too — the fix rewrites it after the filing set
/// `Filed`, and must not rewind it.
#[tokio::test]
async fn the_capture_being_filed_stays_filed_after_its_own_word_fix() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [], "preferences": [],
            "word_fixes": [{"heard": "kubernetis", "right": "Kubernetes"}]
        }),
    );
    let earlier = tb.save_enriched_capture("a voice message").await;
    tb.add_transcript(earlier, "meet Kubernetis at the rack")
        .await;
    let id = tb
        .save_enriched_capture("by the way it's Kubernetes, not Kubernetis")
        .await;
    tb.add_transcript(id, "it's Kubernetes, not Kubernetis")
        .await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let capture = tb.load(id).await;
    assert_eq!(
        capture.status,
        CaptureStatus::Filed,
        "the capture stays filed"
    );
    assert_eq!(
        capture.enrichment.transcript.as_deref(),
        Some("it's Kubernetes, not Kubernetes"),
        "the fix rewrote the capture's own transcript"
    );
    assert_eq!(
        tb.load(earlier).await.enrichment.transcript.as_deref(),
        Some("meet Kubernetes at the rack"),
        "the earlier transcript is fixed too"
    );
}

/// Queues a quick-pass reply carrying one word fix and nothing else.
fn answer_with_fix(tb: &Testbed, heard: &str, right: &str) {
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [], "preferences": [],
            "word_fixes": [{"heard": heard, "right": right}]
        }),
    );
}

/// The model's own guess about a single voice
/// note is not a correction. Nothing is stored and the transcript stays.
#[tokio::test]
async fn a_guess_about_the_same_voice_note_is_not_learned() {
    let tb = Testbed::new();
    answer_with_fix(&tb, "designer", "any");
    let id = tb.save_enriched_capture("").await;
    let said = "Just like one designer also can work on the PC";
    tb.add_transcript(id, said).await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    assert!(outcome.word_fixes.is_empty());
    assert!(outcome.word_fix_counts.is_empty());
    assert!(tb.store.vocabulary().await.unwrap().is_empty());
    assert_eq!(
        tb.load(id).await.enrichment.transcript.as_deref(),
        Some(said)
    );
}

/// A voice note saved first, then a typed correction: learned and applied.
#[tokio::test]
async fn a_typed_correction_of_an_earlier_voice_note_is_learned() {
    let tb = Testbed::new();
    answer_with_fix(&tb, "kubernetis", "Kubernetes");
    let earlier = tb.save_enriched_capture("a voice message").await;
    tb.add_transcript(earlier, "meet Kubernetis at the rack")
        .await;
    let id = tb
        .save_enriched_capture("by the way it's Kubernetes, not Kubernetis")
        .await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    assert_eq!(
        outcome.word_fixes,
        vec![("kubernetis".to_string(), "Kubernetes".to_string())]
    );
    assert_eq!(
        tb.load(earlier).await.enrichment.transcript.as_deref(),
        Some("meet Kubernetes at the rack")
    );
}

/// A typed correction with no earlier capture saying the heard word is refused.
#[tokio::test]
async fn a_correction_without_an_earlier_capture_is_refused() {
    let tb = Testbed::new();
    answer_with_fix(&tb, "kubernetis", "Kubernetes");
    let other = tb.save_enriched_capture("a voice message").await;
    tb.add_transcript(other, "meet somebody at the rack").await;
    let id = tb
        .save_enriched_capture("by the way it's Kubernetes, not Kubernetis")
        .await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    assert!(outcome.word_fixes.is_empty());
    assert!(tb.store.vocabulary().await.unwrap().is_empty());
}

/// An earlier capture says "Kubernetis" but the correction never writes "Kubernetes": refused.
#[tokio::test]
async fn a_correction_without_the_right_form_is_refused() {
    let tb = Testbed::new();
    answer_with_fix(&tb, "kubernetis", "Kubernetes");
    let earlier = tb.save_enriched_capture("a voice message").await;
    tb.add_transcript(earlier, "meet Kubernetis at the rack")
        .await;
    let id = tb.save_enriched_capture("that name was wrong").await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    assert!(outcome.word_fixes.is_empty());
    assert!(tb.store.vocabulary().await.unwrap().is_empty());
    assert_eq!(
        tb.load(earlier).await.enrichment.transcript.as_deref(),
        Some("meet Kubernetis at the rack")
    );
}

/// `apply_word_fix` refuses trivial fixes (short, case-equal or common words)
/// and changes nothing; `kubernetis → Kubernetes` still works.
#[tokio::test]
async fn apply_word_fix_refuses_trivial_fixes() {
    let tb = Testbed::new();
    let apple = tb.seed(ItemKind::Note, "an apple a day").await;
    let the_end = tb.seed(ItemKind::Note, "The end").await;

    for (heard, right) in [("an", "Ann"), ("the", "The"), ("it", "IT")] {
        let report = apply_word_fix(&tb.deps(), heard, right).await.unwrap();
        assert_eq!(
            report,
            WordFixReport {
                items: 0,
                transcripts: 0,
                run: None,
            },
            "{heard} → {right} must be refused"
        );
    }
    assert_eq!(
        tb.store.item(apple).await.unwrap().unwrap().title,
        "an apple a day"
    );
    assert_eq!(
        tb.store.item(the_end).await.unwrap().unwrap().title,
        "The end"
    );

    let rack = tb.seed(ItemKind::Note, "Kubernetis's rack").await;
    let report = apply_word_fix(&tb.deps(), "kubernetis", "Kubernetes")
        .await
        .unwrap();
    assert_eq!(report.items, 1, "the real fix still works");
    assert_eq!(
        tb.store.item(rack).await.unwrap().unwrap().title,
        "Kubernetes's rack"
    );
}

/// The quick pass does not store trivial fixes; the real one is stored and
/// applied (the transcript is fixed, and "it" stays untouched).
#[tokio::test]
async fn the_quick_pass_refuses_to_store_trivial_fixes() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [], "preferences": [],
            "word_fixes": [
                {"heard": "an", "right": "Ann"},
                {"heard": "the", "right": "The"},
                {"heard": "it", "right": "IT"},
                {"heard": "kubernetis", "right": "Kubernetes"}
            ]
        }),
    );
    let earlier = tb.save_enriched_capture("a voice message").await;
    tb.add_transcript(earlier, "it was Kubernetis").await;
    let id = tb
        .save_enriched_capture("it's Kubernetes, not Kubernetis")
        .await;
    let apple = tb.seed(ItemKind::Note, "an apple a day").await;
    let rack = tb.seed(ItemKind::Note, "Kubernetis's rack").await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    assert_eq!(
        outcome.word_fixes,
        vec![("kubernetis".to_string(), "Kubernetes".to_string())],
        "only the real fix is kept"
    );
    assert_eq!(
        tb.store.vocabulary().await.unwrap(),
        vec![VocabularyEntry {
            heard: "kubernetis".to_string(),
            right: "Kubernetes".to_string(),
        }],
        "nothing trivial is stored"
    );
    assert_eq!(
        tb.store.item(apple).await.unwrap().unwrap().title,
        "an apple a day",
        "the trivial fix rewrote nothing"
    );
    assert_eq!(
        tb.store.item(rack).await.unwrap().unwrap().title,
        "Kubernetes's rack"
    );
    assert_eq!(
        tb.load(earlier).await.enrichment.transcript.as_deref(),
        Some("it was Kubernetes"),
        "the real fix applied; 'it' stayed"
    );
}

/// Seeds `count` transcripts, the first `hits` carrying `word` as a whole token
/// (case varies), the rest not; returns nothing — the testbed holds the captures.
async fn seed_transcripts(tb: &Testbed, count: usize, hits: usize, word: &str) {
    for i in 0..count {
        let id = tb.save_enriched_capture(&format!("message {i}")).await;
        let transcript = if i < hits {
            // Case varies: the check case-folds, in any language.
            if i % 2 == 0 {
                format!("meet {word} at the rack")
            } else {
                format!("meet {} at the rack", word.to_uppercase())
            }
        } else {
            "nothing about it".to_string()
        };
        tb.add_transcript(id, &transcript).await;
    }
}

/// The frequency comes from the user's own data — a fix whose
/// `heard` appears in 30 of 100 seeded transcripts (≥ 20% of them and ≥ 5) is
/// refused, and nothing is rewritten. No word list decides this.
#[tokio::test]
async fn a_fix_for_a_word_the_transcripts_already_say_is_refused() {
    let tb = Testbed::new();
    let note = tb.seed(ItemKind::Note, "Kubernetis's rack").await;
    seed_transcripts(&tb, 100, 30, "kubernetis").await;

    let report = apply_word_fix(&tb.deps(), "kubernetis", "Kubernetes")
        .await
        .unwrap();

    assert_eq!(
        report,
        WordFixReport {
            items: 0,
            transcripts: 0,
            run: None,
        },
        "30 of 100 transcripts say the word: refused"
    );
    assert_eq!(
        tb.store.item(note).await.unwrap().unwrap().title,
        "Kubernetis's rack",
        "the refusal changes nothing"
    );
}

/// A misheard name present in only 2 of the scanned transcripts is
/// below both bars (≥ 5 hits, ≥ 20%) — the fix is accepted and applied.
#[tokio::test]
async fn a_rare_mishearing_is_accepted() {
    let tb = Testbed::new();
    let note = tb.seed(ItemKind::Note, "Kubernetis's rack").await;
    seed_transcripts(&tb, 100, 2, "kubernetis").await;

    let report = apply_word_fix(&tb.deps(), "kubernetis", "Kubernetes")
        .await
        .unwrap();

    assert_eq!(report.items, 1, "the item is rewritten");
    assert_eq!(report.transcripts, 2, "the two transcripts are rewritten");
    assert_eq!(
        tb.store.item(note).await.unwrap().unwrap().title,
        "Kubernetes's rack"
    );
}

/// The rule works for a Cyrillic word too — case-folded whole-token
/// matching in any language: 30 of 100 transcripts say "кюкир" (mixed case) →
/// refused; a rare Cyrillic word is accepted.
#[tokio::test]
async fn the_frequency_rule_works_for_a_cyrillic_word() {
    let tb = Testbed::new();
    seed_transcripts(&tb, 100, 30, "кюкир").await;

    let report = apply_word_fix(&tb.deps(), "кюкир", "Кюкер").await.unwrap();
    assert_eq!(
        report,
        WordFixReport {
            items: 0,
            transcripts: 0,
            run: None,
        },
        "the common Cyrillic word is refused"
    );

    // A rare Cyrillic word: 2 of the same transcripts — accepted.
    let rare = tb.seed(ItemKind::Note, "Щепън рафта").await;
    seed_transcripts(&tb, 10, 2, "щепън").await;
    let report = apply_word_fix(&tb.deps(), "щепън", "Щепан").await.unwrap();
    assert_eq!(report.items, 1, "the rare Cyrillic fix is applied");
    assert_eq!(
        tb.store.item(rare).await.unwrap().unwrap().title,
        "Щепан рафта"
    );
}

/// Trivial is structural: same tokens after case-fold and punctuation drop.
#[test]
fn trivial_is_structural() {
    assert!(letopis_engine::wordfix::is_trivial("Иван", "иван"));
    assert!(letopis_engine::wordfix::is_trivial("season.", "season"));
    assert!(letopis_engine::wordfix::is_trivial("season", "Season"));
    assert!(!letopis_engine::wordfix::is_trivial("seasion", "season"));
}

/// A multi-word `heard` is a phrase — its tokens must occur contiguously
/// and in order; a single word still occurs anywhere.
#[test]
fn a_two_word_heard_must_appear_as_a_phrase() {
    assert!(
        !letopis_engine::wordfix::contains_heard("the house of the kubernetes", "kubernetes house"),
        "the words apart are not the phrase"
    );
    assert!(
        letopis_engine::wordfix::contains_heard("The Kubernetes, house!", "kubernetes house"),
        "the phrase occurs, case and punctuation folded"
    );
    assert!(
        letopis_engine::wordfix::contains_heard("meet Kubernetis at the rack", "kubernetis"),
        "a single word still occurs anywhere"
    );
}

/// Every log event's fields as one string per event, so a test can see what the
/// owner's words reach the log. The `Visit` below keeps every field, string ones
/// included (the default `record_str` forwards to `record_debug`).
#[derive(Debug, Default)]
struct FieldLog;

static EVENTS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

impl tracing::Subscriber for FieldLog {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        struct Fields(Vec<String>);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.push(format!("{}={:?}", field.name(), value));
            }
        }
        let mut fields = Fields(Vec::new());
        event.record(&mut fields);
        EVENTS.lock().unwrap().push(fields.0.join(" "));
    }
}

/// The user's words (`heard`, `right`) never reach a
/// log line — only their character counts do. All seven refusal lines are driven,
/// each with its own distinctive words: in `learn.rs` over the cap, trivial, right
/// form not in this message, not heard earlier and common; in `wordfix.rs` trivial
/// and common. Each message appears — with its own pair of counts, proving the line
/// was reached — and none of the words do.
#[tokio::test]
async fn word_fix_logs_carry_no_owner_words() {
    let _ = tracing::subscriber::set_global_default(FieldLog);
    let tb = Testbed::new();
    // The transcripts for the two "common" refusals — one word for the learn step,
    // one for apply_word_fix; 30 of 30 is past both bars.
    seed_transcripts(&tb, 30, 30, "fjard").await;
    seed_transcripts(&tb, 30, 30, "grib").await;

    // wordfix.rs: the trivial and the common refusal.
    assert_eq!(
        apply_word_fix(&tb.deps(), "Troll", "TROLL").await.unwrap(),
        WordFixReport {
            items: 0,
            transcripts: 0,
            run: None,
        },
        "the trivial fix is refused"
    );
    assert_eq!(
        apply_word_fix(&tb.deps(), "grib", "Gribb").await.unwrap(),
        WordFixReport {
            items: 0,
            transcripts: 0,
            run: None,
        },
        "the common fix is refused"
    );

    // learn.rs: over the cap, trivial, right not in this message, not heard
    // earlier, common — each fix reaches its own check.
    let long_heard = format!("Kaput{}", "x".repeat(60));
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [], "preferences": [],
            "word_fixes": [
                { "heard": long_heard, "right": "Quap" },
                { "heard": "Vela", "right": "VELA" },
                { "heard": "Plinth", "right": "Gauge" },
                { "heard": "Verge", "right": "Wren" },
                { "heard": "Fjard", "right": "Fjaerd" }
            ]
        }),
    );
    let id = tb.save_enriched_capture("by the way Wren and Fjaerd").await;
    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();
    assert!(outcome.word_fixes.is_empty(), "no fix is learned");

    let log = EVENTS.lock().unwrap().clone();
    // Each of the seven lines was reached: its message with its own pair of
    // counts, a pair no other refusal in this test produces.
    for (message, heard_chars, right_chars) in [
        ("dropped a word fix over the cap", 65, 4),
        ("refused a trivial word fix", 4, 4),
        (
            "refused a word fix: the right form is not in this message",
            6,
            5,
        ),
        (
            "refused a word fix: no earlier capture's transcript contains the heard word",
            5,
            4,
        ),
        (
            "refused a word fix: the word is common in the user's transcripts",
            5,
            6,
        ),
        ("refused a trivial word fix", 5, 5),
        (
            "refused a word fix: the word is common in the user's transcripts",
            4,
            5,
        ),
    ] {
        assert!(
            log.iter().any(|line| {
                line.contains(message)
                    && line.contains(&format!("heard_chars={heard_chars}"))
                    && line.contains(&format!("right_chars={right_chars}"))
            }),
            "the refusal line was reached: {message} ({heard_chars}/{right_chars}): {log:?}"
        );
    }
    // None of the words reach a line.
    for word in [
        "kaput", "quap", "vela", "plinth", "gauge", "verge", "wren", "fjard", "fjaerd", "troll",
        "grib",
    ] {
        assert!(
            !log.iter().any(|line| line.to_lowercase().contains(word)),
            "the word {word} is not logged: {log:?}"
        );
    }
}
