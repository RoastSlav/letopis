//! Deterministic scoring of one golden case: expected items are
//! matched to the items the run produced or updated by best title similarity
//! (normalized, case-folded), then scored field by field — kind, status, due
//! (date equality), topics (Jaccard), project and person (title equality),
//! plus strength (equality) and waiting_on (containment or Jaccard) when the
//! expectation names them. A repeating expectation scores the
//! recurrence's rule and, when it names an anchor, the occurrence it falls
//! on. Missing and extra items count 0; the same run
//! always scores the same.

use jiff::civil::Date;
use letopis_core::golden::GoldenExpected;
use letopis_core::item::{ItemKind, ItemStatus, Strength, Topic};
use std::collections::BTreeSet;

/// The lowest title similarity a pair may have to be matched at all: Jaccard
/// of the word sets of the normalized titles (an exact match is 1.0).
const MATCH_SIMILARITY: f64 = 0.33;

/// The lowest word-set Jaccard two `waiting_on` values may have to match:
/// "more money" against "money" is 0.5 and matches.
const WAITING_SIMILARITY: f64 = 0.5;

/// One item the run produced — created or updated — as the scorer sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct Produced {
    /// What the item is.
    pub kind: ItemKind,
    /// Its title.
    pub title: String,
    /// Its status.
    pub status: ItemStatus,
    /// When it is due, when it has one.
    pub due: Option<Date>,
    /// How often its date comes back.
    pub repeat: Option<letopis_core::repeat::Repeat>,
    /// Its topics.
    pub topics: Vec<Topic>,
    /// The project it belongs to, by title, when it points at one.
    pub project: Option<String>,
    /// The person it is for or about, by title, when it points at one.
    pub person: Option<String>,
    /// How strongly the user means it, for an intention.
    pub strength: Option<Strength>,
    /// What it waits on, when it waits.
    pub waiting_on: Option<String>,
    /// Whether it is an update to an item the case seeded.
    pub seeded: bool,
    /// The case title of the seeded item this is an update of, when it is one:
    /// an expectation with an `update_of` matches only a produced item whose
    /// normalized `seeded_title` equals the normalized `update_of`.
    pub seeded_title: Option<String>,
}

/// One case's score.
#[derive(Debug, Clone, PartialEq)]
pub struct CaseScore {
    /// 0–1: the matched pairs' field scores, over the expected items plus the
    /// produced items that matched nothing — a missing or extra item counts 0.
    pub score: f64,
    /// The first thing that is not perfect: a field name, then "missing item",
    /// then "extra item"; `None` when nothing is off.
    pub first_mismatch: Option<&'static str>,
}

/// Scores one case: `expected` against the items `produced`, with the kinds and
/// titles of the items the case seeded (`seeded`) steering the matches. Pure and
/// deterministic.
#[must_use]
pub fn score_case(
    expected: &[GoldenExpected],
    produced: &[Produced],
    seeded: &[(ItemKind, String)],
) -> CaseScore {
    let matches = match_pairs(expected, produced, seeded);
    let mut points = 0.0;
    let mut first_mismatch = None;
    for (e, p) in &matches {
        points += field_scores(&expected[*e], &produced[*p]);
        if first_mismatch.is_none() {
            first_mismatch = mismatch_field(&expected[*e], &produced[*p]);
        }
    }
    let unmatched_produced = produced.len().saturating_sub(matches.len());
    let denominator = expected.len() + unmatched_produced;
    let score = if denominator == 0 {
        1.0
    } else {
        points / denominator as f64
    };
    if first_mismatch.is_none() && score < 1.0 {
        // Everything matched is perfect; what is left is missing or extra.
        first_mismatch = if expected.len() > matches.len() {
            Some("missing item")
        } else {
            Some("extra item")
        };
    }
    CaseScore {
        score,
        first_mismatch,
    }
}

/// The mean of case scores — the report's total. An empty set scores 0.0.
#[must_use]
pub fn mean(scores: &[f64]) -> f64 {
    if scores.is_empty() {
        return 0.0;
    }
    scores.iter().sum::<f64>() / scores.len() as f64
}

/// Matches expected items to produced items, best title similarity first. A
/// pair is a candidate only when it may match at all: an expected item whose
/// kind **and** normalized title name a seeded item may only match an update
/// to a seeded item — filing a new one does not satisfy it ("4 updates, 0
/// new items"). An expectation carrying an `update_of` is stricter: only a
/// produced item that is an update of **that** seeded item (its normalized
/// `seeded_title` equals the normalized `update_of`) may match, whatever the
/// titles. The kind is part of the test: a `Thing` expected
/// alongside the seeded intention it replaces is a new item, not an update to
/// it, so it pairs with the produced Thing instead of being stranded.
/// Greedy over pairs sorted by similarity (ties: expected order, then produced
/// order), so the result is deterministic; a pair below [`MATCH_SIMILARITY`]
/// never matches. Returns (expected index, produced index) pairs in expected
/// order.
fn match_pairs(
    expected: &[GoldenExpected],
    produced: &[Produced],
    seeded: &[(ItemKind, String)],
) -> Vec<(usize, usize)> {
    let mut pairs: Vec<(f64, usize, usize)> = Vec::new();
    for (e, want) in expected.iter().enumerate() {
        let seeded_like = seeded.iter().any(|(kind, title)| {
            want.kind.is_none_or(|k| k == *kind) && normalize(title) == normalize(&want.title)
        });
        for (p, got) in produced.iter().enumerate() {
            if let Some(update_of) = &want.update_of {
                let is_that_update = got.seeded
                    && got
                        .seeded_title
                        .as_deref()
                        .is_some_and(|title| normalize(title) == normalize(update_of));
                if !is_that_update {
                    continue;
                }
            } else if seeded_like && !got.seeded {
                continue;
            }
            let sim = similarity(&want.title, &got.title);
            if sim >= MATCH_SIMILARITY {
                pairs.push((sim, e, p));
            }
        }
    }
    pairs.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let mut taken_expected = vec![false; expected.len()];
    let mut taken_produced = vec![false; produced.len()];
    let mut matches: Vec<(usize, usize)> = Vec::new();
    for (_, e, p) in pairs {
        if taken_expected[e] || taken_produced[p] {
            continue;
        }
        taken_expected[e] = true;
        taken_produced[p] = true;
        matches.push((e, p));
    }
    matches
}

/// A title for matching: case-folded, trimmed, inner whitespace collapsed.
fn normalize(title: &str) -> String {
    title
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Title similarity for matching: 1.0 when the normalized titles are equal,
/// else the Jaccard of their word sets.
fn similarity(a: &str, b: &str) -> f64 {
    let (na, nb) = (normalize(a), normalize(b));
    if na == nb {
        return 1.0;
    }
    let ta: BTreeSet<&str> = na.split(' ').collect();
    let tb: BTreeSet<&str> = nb.split(' ').collect();
    let shared = ta.intersection(&tb).count();
    let union = ta.union(&tb).count();
    if union == 0 {
        0.0
    } else {
        shared as f64 / union as f64
    }
}

/// The scored fields of one matched pair, as their mean (0–1): kind, status,
/// due, topics, project, person — the design's field list — plus
/// strength and waiting_on **only when the expectation names them**: an
/// expectation that leaves them `None` does not pin the field, so
/// it is left out of the mean rather than scored against an absent value.
/// A repeating expectation scores the recurrence's rule and its
/// occurrence (see [`repeat_score`]) instead of the due
/// date: the anchor is the model's "next occurrence at run time", so it
/// cannot be pinned as a plain date.
fn field_scores(want: &GoldenExpected, got: &Produced) -> f64 {
    let mut scores = Vec::new();
    if let Some(kind) = want.kind {
        scores.push(f64::from(kind == got.kind));
    }
    if let Some(status) = want.status {
        scores.push(f64::from(status == got.status));
    }
    scores.push(topic_score(&want.topics, &got.topics));
    scores.push(f64::from(title_eq(
        want.project.as_deref(),
        got.project.as_deref(),
    )));
    scores.push(f64::from(title_eq(
        want.person.as_deref(),
        got.person.as_deref(),
    )));
    if let Some(want_repeat) = &want.repeat {
        scores.push(f64::from(repeat_score(want_repeat, want.due, got)));
    } else {
        scores.push(f64::from(want.due == got.due));
    }
    if let Some(strength) = want.strength {
        scores.push(f64::from(got.strength == Some(strength)));
    }
    if let Some(waiting) = &want.waiting_on {
        scores.push(waiting_score(waiting, got.waiting_on.as_deref()));
    }
    scores.iter().sum::<f64>() / scores.len() as f64
}

/// The repeat field of a repeating expectation: the
/// rule must match, and when the expectation names an anchor the produced
/// date must be an occurrence of the rule (`occurs_on`) — a yearly date falls
/// on the expected month and day whatever year the run lands in, so the check
/// is run-date independent. An expectation without an anchor scores the rule
/// alone, as before; one that names an anchor but a run that left the item
/// without a date misses.
fn repeat_score(
    want_repeat: &letopis_core::repeat::Repeat,
    want_due: Option<Date>,
    got: &Produced,
) -> bool {
    let Some(got_repeat) = got.repeat.as_ref() else {
        return false;
    };
    if got_repeat.rule != want_repeat.rule {
        return false;
    }
    match (want_due, got.due) {
        (Some(anchor), Some(date)) => got_repeat.occurs_on(anchor, date),
        (Some(_), None) => false,
        (None, _) => true,
    }
}

/// The waiting_on field: normalized containment or word-set
/// Jaccard of at least [`WAITING_SIMILARITY`] — "more money" matches "money",
/// and the expectation's value absent from the produced item is a miss.
fn waiting_score(want: &str, got: Option<&str>) -> f64 {
    let Some(got) = got else { return 0.0 };
    let (w, g) = (normalize(want), normalize(got));
    if w == g {
        return 1.0;
    }
    let tw: BTreeSet<&str> = w.split(' ').collect();
    let tg: BTreeSet<&str> = g.split(' ').collect();
    // Containment: every word of one side is in the other ("money" ⊆ "more money").
    if tw.is_subset(&tg) || tg.is_subset(&tw) {
        return 1.0;
    }
    let shared = tw.intersection(&tg).count();
    let union = tw.union(&tg).count();
    if union > 0 && shared as f64 / union as f64 >= WAITING_SIMILARITY {
        return 1.0;
    }
    0.0
}

/// The topics field: the Jaccard of the topic slugs; two empty sets match.
fn topic_score(want: &[Topic], got: &[Topic]) -> f64 {
    if want.is_empty() && got.is_empty() {
        return 1.0;
    }
    let w: BTreeSet<&str> = want.iter().map(Topic::as_str).collect();
    let g: BTreeSet<&str> = got.iter().map(Topic::as_str).collect();
    let shared = w.intersection(&g).count();
    let union = w.union(&g).count();
    if union == 0 {
        1.0
    } else {
        shared as f64 / union as f64
    }
}

/// The project/person field: both absent, or both present and equal after
/// normalization (case folded, trimmed).
fn title_eq(want: Option<&str>, got: Option<&str>) -> bool {
    match (want, got) {
        (None, None) => true,
        (Some(w), Some(g)) => normalize(w) == normalize(g),
        _ => false,
    }
}

/// The first field of a matched pair that is not perfect, in the design's
/// order: kind, status, due (or the recurrence's rule and occurrence for a
/// repeating expectation), topics, project, person,
/// then strength and waiting_on — the last two only when the expectation
/// names them, matching [`field_scores`].
fn mismatch_field(want: &GoldenExpected, got: &Produced) -> Option<&'static str> {
    if let Some(kind) = want.kind
        && kind != got.kind
    {
        return Some("kind");
    }
    if let Some(status) = want.status
        && status != got.status
    {
        return Some("status");
    }
    if let Some(want_repeat) = &want.repeat {
        if !repeat_score(want_repeat, want.due, got) {
            return Some("repeat");
        }
    } else if want.due != got.due {
        return Some("due");
    }
    if topic_score(&want.topics, &got.topics) < 1.0 {
        return Some("topics");
    }
    if !title_eq(want.project.as_deref(), got.project.as_deref()) {
        return Some("project");
    }
    if !title_eq(want.person.as_deref(), got.person.as_deref()) {
        return Some("person");
    }
    if let Some(strength) = want.strength
        && got.strength != Some(strength)
    {
        return Some("strength");
    }
    if let Some(waiting) = &want.waiting_on
        && waiting_score(waiting, got.waiting_on.as_deref()) < 1.0
    {
        return Some("waiting_on");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_core::item::Provenance;

    /// An expected item: open, extracted, no anchor, no topics or refs.
    fn expected(kind: ItemKind, title: &str) -> GoldenExpected {
        GoldenExpected {
            kind: Some(kind),
            title: title.to_string(),
            status: Some(ItemStatus::Open),
            due: None,
            repeat: None,
            topics: Vec::new(),
            project: None,
            person: None,
            provenance: Provenance::Extracted,
            strength: None,
            waiting_on: None,
            update_of: None,
        }
    }

    /// A produced item mirroring an expected one, open and unsponsored.
    fn produced(kind: ItemKind, title: &str) -> Produced {
        Produced {
            kind,
            title: title.to_string(),
            status: ItemStatus::Open,
            due: None,
            repeat: None,
            topics: Vec::new(),
            project: None,
            person: None,
            strength: None,
            waiting_on: None,
            seeded: false,
            seeded_title: None,
        }
    }

    /// An exact match scores 1.0.
    #[test]
    fn an_exact_match_scores_one() {
        let score = score_case(
            &[expected(ItemKind::Task, "Fix the welder pump")],
            &[produced(ItemKind::Task, "Fix the welder pump")],
            &[],
        );
        assert_eq!(score.score, 1.0);
        assert_eq!(score.first_mismatch, None);
    }

    /// Case 0011: a dentist title matches an update-in-place reply.
    #[test]
    fn dentist_case_matches_update_in_place_reply() {
        let want = GoldenExpected {
            kind: None,
            title: "Dentist".to_string(),
            status: None,
            due: Some(jiff::civil::date(2027, 1, 9)),
            repeat: None,
            topics: Vec::new(),
            project: None,
            person: None,
            provenance: Provenance::Extracted,
            strength: None,
            waiting_on: None,
            update_of: None,
        };
        let got = Produced {
            due: Some(jiff::civil::date(2027, 1, 9)),
            seeded: true,
            ..produced(ItemKind::Task, "Call the dentist")
        };
        let score = score_case(
            &[want],
            &[got],
            &[(ItemKind::Task, "Call the dentist".to_string())],
        );
        assert_eq!(score.score, 1.0);
        assert_eq!(score.first_mismatch, None);
    }

    /// An expectation with no kind/status matches either kind and status.
    #[test]
    fn an_expectation_without_kind_or_status_matches_either() {
        let want = GoldenExpected {
            kind: None,
            title: "Dentist appointment".to_string(),
            status: None,
            due: Some(jiff::civil::date(2027, 1, 9)),
            repeat: None,
            topics: Vec::new(),
            project: None,
            person: None,
            provenance: Provenance::Extracted,
            strength: None,
            waiting_on: None,
            update_of: None,
        };
        let task = Produced {
            kind: ItemKind::Task,
            status: ItemStatus::Open,
            due: Some(jiff::civil::date(2027, 1, 9)),
            ..produced(ItemKind::Task, "Dentist appointment")
        };
        let event = Produced {
            kind: ItemKind::Event,
            status: ItemStatus::Scheduled,
            due: Some(jiff::civil::date(2027, 1, 9)),
            ..produced(ItemKind::Event, "Dentist appointment")
        };
        let task_score = score_case(
            std::slice::from_ref(&want),
            std::slice::from_ref(&task),
            &[],
        );
        let event_score = score_case(&[want], &[event], &[]);
        assert_eq!(task_score.score, 1.0);
        assert_eq!(task_score.first_mismatch, None);
        assert_eq!(event_score.score, 1.0);
        assert_eq!(event_score.first_mismatch, None);
    }

    /// A wrong kind is a field miss: five of six fields, "kind" first.
    #[test]
    fn a_wrong_kind_is_a_field_miss() {
        let score = score_case(
            &[expected(ItemKind::Task, "Fix the welder pump")],
            &[produced(ItemKind::Note, "Fix the welder pump")],
            &[],
        );
        assert!((score.score - 5.0 / 6.0).abs() < 1e-9, "{}", score.score);
        assert_eq!(score.first_mismatch, Some("kind"));
    }

    /// Topics score by Jaccard: one of two shared slugs is half the field.
    #[test]
    fn topics_score_by_jaccard() {
        let mut want = expected(ItemKind::Note, "Home lab notes");
        want.topics = vec![Topic::parse("home-lab").unwrap()];
        let mut got = produced(ItemKind::Note, "Home lab notes");
        got.topics = vec![
            Topic::parse("home-lab").unwrap(),
            Topic::parse("other").unwrap(),
        ];
        let score = score_case(&[want], &[got], &[]);
        assert!(
            (score.score - (5.0 + 0.5) / 6.0).abs() < 1e-9,
            "{}",
            score.score
        );
        assert_eq!(score.first_mismatch, Some("topics"));
        // Two empty topic sets match.
        let plain = score_case(
            &[expected(ItemKind::Note, "Plain")],
            &[produced(ItemKind::Note, "Plain")],
            &[],
        );
        assert_eq!(plain.score, 1.0);
    }

    /// An extra item is a penalty: the perfect match counts, the extra drags
    /// the case to 0.5.
    #[test]
    fn an_extra_item_is_a_penalty() {
        let score = score_case(
            &[expected(ItemKind::Task, "Fix the welder pump")],
            &[
                produced(ItemKind::Task, "Fix the welder pump"),
                produced(ItemKind::Task, "Call the dentist"),
            ],
            &[],
        );
        assert_eq!(score.score, 0.5);
        assert_eq!(score.first_mismatch, Some("extra item"));
    }

    /// A missing item is a penalty too: one perfect match of two expected.
    #[test]
    fn a_missing_item_is_a_penalty() {
        let score = score_case(
            &[
                expected(ItemKind::Task, "Fix the welder pump"),
                expected(ItemKind::Task, "Call the dentist"),
            ],
            &[produced(ItemKind::Task, "Fix the welder pump")],
            &[],
        );
        assert_eq!(score.score, 0.5);
        assert_eq!(score.first_mismatch, Some("missing item"));
    }

    /// Updates count: an expected item whose title names a seeded item must be
    /// met by updating that item — filing a new one scores 0 ("4 updates,
    /// 0 new items"), updating it scores 1.
    #[test]
    fn a_seeded_expectation_needs_an_update_not_a_new_item() {
        let seeded = vec![(ItemKind::Intention, "Presence sensor".to_string())];
        let want = expected(ItemKind::Intention, "Presence sensor");
        let filed_new = produced(ItemKind::Intention, "Presence sensor");
        let score = score_case(std::slice::from_ref(&want), &[filed_new], &seeded);
        assert_eq!(score.score, 0.0, "a new item does not satisfy it");
        assert_eq!(score.first_mismatch, Some("missing item"));
        let mut updated = produced(ItemKind::Intention, "Presence sensor");
        updated.seeded = true;
        let score = score_case(&[want], &[updated], &seeded);
        assert_eq!(score.score, 1.0);
    }

    /// An `update_of` names the seeded item the expectation must update, compared
    /// normalized: the seeded title "Welder pump" and the `update_of` "welder  PUMP"
    /// are the same item, while the expectation's and the produced title stay
    /// "Fix the welder pump". The old title gate cannot catch a newly created item
    /// here (the titles differ), so only the `update_of` rule refuses it; the
    /// update of "Welder pump" satisfies it.
    #[test]
    fn update_of_refuses_a_newly_created_item() {
        let seeded = vec![(ItemKind::Task, "Welder pump".to_string())];
        let mut want = expected(ItemKind::Task, "Fix the welder pump");
        want.update_of = Some("welder  PUMP".to_string());
        let filed_new = produced(ItemKind::Task, "Fix the welder pump");
        let score = score_case(std::slice::from_ref(&want), &[filed_new], &seeded);
        assert!(
            score.score < 1.0,
            "a new item does not satisfy the update_of"
        );
        let mut updated = produced(ItemKind::Task, "Fix the welder pump");
        updated.seeded = true;
        updated.seeded_title = Some("Welder pump".to_string());
        let score = score_case(&[want], &[updated], &seeded);
        assert_eq!(score.score, 1.0, "the update of that item satisfies it");
    }

    /// An `update_of` must be an update of **that** item: a seeded item whose
    /// `seeded_title` names a different seeded item does not satisfy it, even
    /// with the expectation's own title.
    #[test]
    fn update_of_refuses_an_update_of_another_seeded_item() {
        let seeded = vec![(ItemKind::Task, "Call the dentist".to_string())];
        let mut want = expected(ItemKind::Task, "Fix the welder pump");
        want.update_of = Some("Fix the welder pump".to_string());
        let mut updated = produced(ItemKind::Task, "Fix the welder pump");
        updated.seeded = true;
        updated.seeded_title = Some("Call the dentist".to_string());
        let score = score_case(&[want], &[updated], &seeded);
        assert!(
            score.score < 1.0,
            "an update of another seeded item does not satisfy it"
        );
    }

    /// An expectation for a Thing the run creates beside the seeded
    /// item it replaces is not stranded by the shared title — the kind is part of
    /// the seeded gate, so the achieved want pairs with the updated intention and
    /// the owned Thing pairs with the created Thing: 1.0, not the ~0.33 the
    /// title-only gate gave (golden case 13).
    #[test]
    fn a_thing_expected_beside_a_seeded_intention_pairs_with_the_created_thing() {
        let seeded = vec![(ItemKind::Intention, "Roseberry Pi 5".to_string())];
        let mut want_intention = expected(ItemKind::Intention, "Roseberry Pi 5");
        want_intention.status = Some(ItemStatus::Achieved);
        let mut want_thing = expected(ItemKind::Thing, "Roseberry Pi 5");
        want_thing.status = Some(ItemStatus::Owned);
        let mut got_intention = produced(ItemKind::Intention, "Roseberry Pi 5");
        got_intention.status = ItemStatus::Achieved;
        got_intention.seeded = true;
        let mut got_thing = produced(ItemKind::Thing, "Roseberry Pi 5");
        got_thing.status = ItemStatus::Owned;
        let score = score_case(
            &[want_intention, want_thing],
            &[got_intention, got_thing],
            &seeded,
        );
        assert_eq!(score.score, 1.0, "both expectations pair");
        assert_eq!(score.first_mismatch, None);
    }

    /// A close title still matches (normalized, case folded); an unrelated
    /// title does not.
    #[test]
    fn titles_match_by_similarity_not_exactness() {
        let score = score_case(
            &[expected(ItemKind::Task, "Fix the welder pump")],
            &[produced(ItemKind::Task, "fix  WELDER pump")],
            &[],
        );
        assert_eq!(score.score, 1.0);
        let score = score_case(
            &[expected(ItemKind::Task, "Call the dentist")],
            &[produced(ItemKind::Task, "Fix the welder pump")],
            &[],
        );
        assert_eq!(score.score, 0.0);
        assert_eq!(score.first_mismatch, Some("missing item"));
    }

    /// Status, due and the project/person fields score as the design lists.
    #[test]
    fn the_other_fields_score_their_equality() {
        // Status.
        let mut want = expected(ItemKind::Task, "Repaint the walls");
        want.status = Some(ItemStatus::Done);
        let score = score_case(
            &[want],
            &[produced(ItemKind::Task, "Repaint the walls")],
            &[],
        );
        assert_eq!(score.first_mismatch, Some("status"));
        // Due.
        let mut want = expected(ItemKind::Task, "Pay the gas bill");
        want.due = Some("2026-12-15".parse().unwrap());
        let score = score_case(
            &[want],
            &[produced(ItemKind::Task, "Pay the gas bill")],
            &[],
        );
        assert_eq!(score.first_mismatch, Some("due"));
        // Project: expected names one, the item points nowhere.
        let mut want = expected(ItemKind::Task, "Fix the roof");
        want.project = Some("Teeth".to_string());
        let score = score_case(&[want], &[produced(ItemKind::Task, "Fix the roof")], &[]);
        assert_eq!(score.first_mismatch, Some("project"));
        // Person: case-folded title equality.
        let mut want = expected(ItemKind::Task, "Call Ivan");
        want.person = Some("ivan".to_string());
        let mut got = produced(ItemKind::Task, "Call Ivan");
        got.person = Some("Ivan".to_string());
        let score = score_case(&[want], &[got], &[]);
        assert_eq!(score.score, 1.0);
    }

    /// Nothing expected and nothing produced is a perfect "filed nothing"
    /// case; nothing expected but something produced scores 0.
    #[test]
    fn a_filed_nothing_case_scores_what_it_should() {
        let score = score_case(&[], &[], &[]);
        assert_eq!(score.score, 1.0);
        assert_eq!(score.first_mismatch, None);
        let score = score_case(&[], &[produced(ItemKind::Task, "Something")], &[]);
        assert_eq!(score.score, 0.0);
        assert_eq!(score.first_mismatch, Some("extra item"));
    }

    /// Strength and waiting_on score when the expectation names them:
    /// a wrong strength is a field miss, "more money" matches
    /// "money", and an expectation that leaves them `None` ignores whatever the
    /// run produced.
    #[test]
    fn strength_and_waiting_on_score_when_expected() {
        // A wrong strength is a miss: the intention's strength is someday, the
        // run files planned — seven fields scored (the six plus strength), six
        // perfect, and "strength" is the first mismatch.
        let mut want = expected(ItemKind::Intention, "Buy a telescope");
        want.strength = Some(Strength::Someday);
        let mut got = produced(ItemKind::Intention, "Buy a telescope");
        got.strength = Some(Strength::Planned);
        let score = score_case(&[want], &[got], &[]);
        assert!(
            (score.score - 6.0 / 7.0).abs() < 1e-9,
            "one of seven fields is off: {}",
            score.score
        );
        assert_eq!(score.first_mismatch, Some("strength"));

        // "more money" matches "money": containment, so the field is perfect.
        let mut want = expected(ItemKind::Intention, "Buy a telescope");
        want.waiting_on = Some("money".to_string());
        let mut got = produced(ItemKind::Intention, "Buy a telescope");
        got.waiting_on = Some("more money".to_string());
        let score = score_case(&[want], &[got], &[]);
        assert_eq!(score.score, 1.0, "containment matches");
        assert_eq!(score.first_mismatch, None);

        // An expectation that names neither field ignores what the run produced:
        // a produced strength and waiting_on do not drag the score down.
        let mut got = produced(ItemKind::Intention, "Buy a telescope");
        got.strength = Some(Strength::Promised);
        got.waiting_on = Some("a sale".to_string());
        let score = score_case(
            &[expected(ItemKind::Intention, "Buy a telescope")],
            &[got],
            &[],
        );
        assert_eq!(score.score, 1.0, "an unspoken field is not scored");
    }

    /// A repeating expectation scores the rule, not the date: the anchor
    /// is the model's "next occurrence at run time", so any anchor matches, and
    /// a wrong rule is the "repeat" mismatch.
    #[test]
    fn a_repeating_expectation_scores_the_rule_not_the_date() {
        let yearly = letopis_core::repeat::Repeat {
            rule: letopis_core::repeat::RepeatRule::Yearly,
            end: None,
            lead_days: None,
        };
        let monthly = letopis_core::repeat::Repeat {
            rule: letopis_core::repeat::RepeatRule::Monthly,
            end: None,
            lead_days: None,
        };
        // The right rule matches whatever anchor the run dated it to.
        let mut want = expected(ItemKind::Event, "Mira's birthday");
        want.repeat = Some(yearly);
        let mut got = produced(ItemKind::Event, "Mira's birthday");
        got.repeat = Some(yearly);
        got.due = Some("2027-03-12".parse().unwrap());
        let score = score_case(std::slice::from_ref(&want), &[got], &[]);
        assert_eq!(score.score, 1.0, "the anchor is not scored");
        // A wrong rule is a field miss, "repeat" first.
        let mut got = produced(ItemKind::Event, "Mira's birthday");
        got.repeat = Some(monthly);
        got.due = Some("2026-01-31".parse().unwrap());
        let score = score_case(std::slice::from_ref(&want), &[got], &[]);
        assert!(
            (score.score - 5.0 / 6.0).abs() < 1e-9,
            "one of six fields is off: {}",
            score.score
        );
        assert_eq!(score.first_mismatch, Some("repeat"));
        // No repeat expected: the due date still scores as before.
        let mut want = expected(ItemKind::Task, "Pay the gas bill");
        want.due = Some("2026-12-15".parse().unwrap());
        let score = score_case(
            std::slice::from_ref(&want),
            &[produced(ItemKind::Task, "Pay the gas bill")],
            &[],
        );
        assert_eq!(score.first_mismatch, Some("due"));
    }

    /// A repeating expectation that names its anchor also
    /// scores the occurrence — the right rule on the wrong day is a "repeat"
    /// mismatch, and the check is run-date independent (a yearly occurrence is
    /// the expected month and day whatever year the run lands in).
    #[test]
    fn a_repeating_expectation_also_scores_the_occurrence() {
        let yearly = letopis_core::repeat::Repeat {
            rule: letopis_core::repeat::RepeatRule::Yearly,
            end: None,
            lead_days: None,
        };
        // The expectation names its anchor: 12 March.
        let mut want = expected(ItemKind::Event, "Mira's birthday");
        want.repeat = Some(yearly);
        want.due = Some("2027-03-12".parse().unwrap());
        // The right rule on the expected day: perfect.
        let mut got = produced(ItemKind::Event, "Mira's birthday");
        got.repeat = Some(yearly);
        got.due = Some("2027-03-12".parse().unwrap());
        let score = score_case(std::slice::from_ref(&want), &[got], &[]);
        assert_eq!(score.score, 1.0);
        // A later year still falls on 12 March: still perfect, so the check
        // does not depend on when the golden runs.
        let mut got = produced(ItemKind::Event, "Mira's birthday");
        got.repeat = Some(yearly);
        got.due = Some("2028-03-12".parse().unwrap());
        let score = score_case(std::slice::from_ref(&want), &[got], &[]);
        assert_eq!(score.score, 1.0, "a yearly occurrence is the month and day");
        // The right rule on the wrong day is the "repeat" mismatch.
        let mut got = produced(ItemKind::Event, "Mira's birthday");
        got.repeat = Some(yearly);
        got.due = Some("2027-03-13".parse().unwrap());
        let score = score_case(std::slice::from_ref(&want), &[got], &[]);
        assert!(
            (score.score - 5.0 / 6.0).abs() < 1e-9,
            "one of six fields is off: {}",
            score.score
        );
        assert_eq!(score.first_mismatch, Some("repeat"));
        // The expected anchor named but the run left the item without a date:
        // the repeat field misses too.
        let mut got = produced(ItemKind::Event, "Mira's birthday");
        got.repeat = Some(yearly);
        let score = score_case(std::slice::from_ref(&want), &[got], &[]);
        assert_eq!(score.first_mismatch, Some("repeat"));
        // An expectation without an anchor still scores the rule alone.
        let mut want = expected(ItemKind::Event, "Mira's birthday");
        want.repeat = Some(yearly);
        let mut got = produced(ItemKind::Event, "Mira's birthday");
        got.repeat = Some(yearly);
        got.due = Some("2030-06-01".parse().unwrap());
        let score = score_case(std::slice::from_ref(&want), &[got], &[]);
        assert_eq!(score.score, 1.0, "no anchor named: the rule alone");
    }

    /// The total is the mean of the case scores; an empty set is 0.0.
    #[test]
    fn the_total_is_the_mean() {
        assert_eq!(mean(&[1.0, 0.5]), 0.75);
        assert_eq!(mean(&[]), 0.0);
    }
}
