//! The pair scoring: code only — no model call, no word list. Two folded name
//! sets ([`fold`](letopis_core::aliases::fold)), the projects their items sit
//! in, and when they were last mentioned are all the evidence a pair gets: name
//! similarity 0.5, shared projects 0.3, mentioned close in time 0.2. A pair at or
//! above [`THRESHOLD`] earns a same-person proposal card — never an auto-merge; the
//! owner decides.

use jiff::SignedDuration;
use letopis_core::aliases::fold;
use std::collections::BTreeSet;

/// The name weight: titles and aliases after the fold.
pub const NAME_WEIGHT: f32 = 0.5;
/// The shared-projects weight.
pub const SHARED_WEIGHT: f32 = 0.3;
/// The close-in-time weight.
pub const TIME_WEIGHT: f32 = 0.2;
/// The threshold a pair's weighted total must reach.
pub const THRESHOLD: f32 = 0.6;
/// Two people mentioned at most this far apart count as close (48 hours).
pub const CLOSE_APART: SignedDuration = SignedDuration::from_hours(48);
/// Mentioned at most this far apart still counts, weaker (one week).
pub const NEAR_APART: SignedDuration = SignedDuration::from_hours(24 * 7);

/// The three parts of a pair's score, each 0..=1, and the weighted total.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Score {
    /// The name similarity.
    pub name: f32,
    /// The shared-projects score.
    pub shared: f32,
    /// The close-in-time score.
    pub time: f32,
}

impl Score {
    /// A score from its three parts.
    #[must_use]
    pub fn new(name: f32, shared: f32, time: f32) -> Self {
        Self { name, shared, time }
    }

    /// The weighted total: [`NAME_WEIGHT`]·name + [`SHARED_WEIGHT`]·shared +
    /// [`TIME_WEIGHT`]·time (the weights sum to 1).
    #[must_use]
    pub fn total(&self) -> f32 {
        NAME_WEIGHT * self.name + SHARED_WEIGHT * self.shared + TIME_WEIGHT * self.time
    }
}

/// The folded name tokens of a person: the title's and every alias's, folded
/// (lowercase, Cyrillic → Latin — [`fold`]), split on whitespace,
/// de-duplicated. "Иван" with the alias "Vanyo" holds `ivan` and `vanyo`.
#[must_use]
pub fn name_tokens(title: &str, aliases: &[String]) -> BTreeSet<String> {
    let mut out: BTreeSet<String> = BTreeSet::new();
    let names: Vec<&str> = std::iter::once(title)
        .chain(aliases.iter().map(String::as_str))
        .collect();
    for name in names {
        let folded = fold(name);
        for token in folded.split_whitespace() {
            out.insert(token.to_string());
        }
    }
    out
}

/// The name similarity: how much of the smaller name's tokens the other holds. "Ivan"
/// against "Ivan Petrov" shares the one token `ivan` — the whole smaller name — so
/// 1.0; names sharing no token score 0. A token overlap on folded names, not an edit
/// distance: "Ivan" and "Ivanov" share nothing, "Ivan Petrov" and "Petrov Ivan" are
/// the same set.
#[must_use]
pub fn name_similarity(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let shared = a.iter().filter(|token| b.contains(*token)).count();
    let smallest = a.len().min(b.len());
    f32::min(shared as f32 / smallest as f32, 1.0)
}

/// The shared-projects score: one shared project is half of it, two or more all of it.
/// Shared projects are the items the two people's items sit in together — the
/// "shared projects/items" signal, computed on the stored `project` refs.
#[must_use]
pub fn shared_score(shared_projects: usize) -> f32 {
    f32::min(shared_projects as f32 / 2.0, 1.0)
}

/// The close-in-time score from the gap between two people's latest activity: within
/// [`CLOSE_APART`] is 1.0, within [`NEAR_APART`] is 0.5, further or unknown is 0.
#[must_use]
pub fn time_score(gap: Option<SignedDuration>) -> f32 {
    match gap {
        None => 0.0,
        Some(gap) if gap <= CLOSE_APART => 1.0,
        Some(gap) if gap <= NEAR_APART => 0.5,
        Some(_) => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A token set from plain words.
    fn set(tokens: &[&str]) -> BTreeSet<String> {
        tokens.iter().map(|token| (*token).to_string()).collect()
    }

    /// The tokens fold and de-duplicate: "Иван" and the alias "IVAN" are one token.
    #[test]
    fn name_tokens_fold_and_dedupe() {
        let tokens = name_tokens("Иван", &["IVAN".to_string(), "Ваньо".to_string()]);
        assert!(
            tokens.contains("ivan"),
            "the fold maps Иван and IVAN to one: {tokens:?}"
        );
        assert!(tokens.contains("vanyo"));
        assert_eq!(
            tokens.len(),
            2,
            "the shared spelling is one token: {tokens:?}"
        );
    }

    /// Names sharing no token score zero; an empty name scores zero against anything.
    #[test]
    fn names_that_share_nothing_score_zero() {
        assert_eq!(name_similarity(&set(&["ivan"]), &set(&["maria"])), 0.0);
        assert_eq!(
            name_similarity(&set(&["ivan", "petrov"]), &set(&["maria"])),
            0.0
        );
        assert_eq!(name_similarity(&set(&[]), &set(&["ivan"])), 0.0);
    }

    /// The pair: "Ivan" is the whole smaller name of "Ivan Petrov" — full marks;
    /// the same name in either order is itself.
    #[test]
    fn a_short_name_against_a_long_one_is_full() {
        assert_eq!(
            name_similarity(&set(&["ivan"]), &set(&["ivan", "petrov"])),
            1.0
        );
        assert_eq!(
            name_similarity(&set(&["ivan", "petrov"]), &set(&["ivan"])),
            1.0
        );
        assert_eq!(
            name_similarity(&set(&["ivan", "petrov"]), &set(&["petrov", "ivan"])),
            1.0
        );
    }

    /// One shared project is half of the signal, two or more all of it.
    #[test]
    fn one_shared_project_is_half() {
        assert_eq!(shared_score(0), 0.0);
        assert_eq!(shared_score(1), 0.5);
        assert_eq!(shared_score(2), 1.0);
        assert_eq!(shared_score(9), 1.0);
    }

    /// Closeness falls off with time: 48 h is close, a week is weak, more is nothing,
    /// and an unknown gap is nothing.
    #[test]
    fn closeness_falls_off_with_time() {
        assert_eq!(time_score(Some(SignedDuration::from_hours(1))), 1.0);
        assert_eq!(time_score(Some(SignedDuration::from_hours(48))), 1.0);
        assert_eq!(time_score(Some(SignedDuration::from_hours(72))), 0.5);
        assert_eq!(time_score(Some(SignedDuration::from_hours(24 * 7))), 0.5);
        assert_eq!(time_score(Some(SignedDuration::from_hours(24 * 8))), 0.0);
        assert_eq!(time_score(None), 0.0);
    }

    /// The weights: the pair — alike name plus one shared project
    /// — passes the threshold; a name alone and shared projects alone do not.
    #[test]
    fn the_weights_put_the_unit_pair_over_the_threshold() {
        let pair = Score::new(
            name_similarity(&set(&["ivan"]), &set(&["ivan", "petrov"])),
            shared_score(1),
            0.0,
        );
        assert!(pair.total() >= THRESHOLD, "{} < {THRESHOLD}", pair.total());
        assert!(
            Score::new(1.0, 0.0, 0.0).total() < THRESHOLD,
            "a name alone"
        );
        assert!(
            Score::new(0.0, 1.0, 0.0).total() < THRESHOLD,
            "shared projects alone"
        );
        assert!(
            Score::new(0.0, 0.0, 1.0).total() < THRESHOLD,
            "closeness alone"
        );
        // Name plus closeness — two alike names mentioned together — reaches it too.
        assert!(Score::new(1.0, 0.0, 1.0).total() >= THRESHOLD);
        // All three is the strongest.
        assert!(Score::new(1.0, 1.0, 1.0).total() >= pair.total());
    }
}
