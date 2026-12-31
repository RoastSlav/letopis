//! Search helpers both stores share: the word split of a search text and the reciprocal
//! rank fusion of the ranked lists. One copy, so the two stores cannot drift apart.

use std::collections::HashMap;

/// The words of a search text, lowercased; a boundary is anything that is not a letter or
/// digit, so short names like `LG` and `G3` survive (the `simple` tsvector keeps them too).
/// Unicode edge: Rust's `is_alphanumeric` and Postgres's `[:alnum:]` may differ on a few
/// rare characters; both split ASCII punctuation identically.
pub fn search_words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// The reciprocal rank fusion constant, k = 60: a rank-1 hit of one arm is worth 1/61, and
/// an item both arms rank beats one only a single arm's top. The value is the one Hindsight
/// and the fusion literature use.
pub const RRF_K: f32 = 60.0;

/// Reciprocal rank fusion: merge ranked id lists **by position, not by raw score**. Each
/// arm contributes `1 / (k + rank)` (ranks start at 1); an item's score is the sum over the
/// arms it appears in. `ts_rank` and cosine similarity are on different scales, so adding
/// them raw lets one side dominate; position-based fusion cannot. Best score first; equal
/// scores fall back to the larger id, every call the same.
pub fn rrf<T: Copy + Eq + Ord + std::hash::Hash>(arms: &[Vec<T>]) -> Vec<(T, f32)> {
    let mut scores: HashMap<T, f32> = HashMap::new();
    for arm in arms {
        for (rank, id) in arm.iter().enumerate() {
            *scores.entry(*id).or_default() += 1.0 / (RRF_K + rank as f32 + 1.0);
        }
    }
    let mut merged: Vec<(T, f32)> = scores.into_iter().collect();
    merged.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::ItemId;
    use uuid::Uuid;

    /// Two ids at the same rank in different arms score the same; the larger id comes
    /// first, so the order is the same on every call.
    #[test]
    fn rrf_ties_fall_back_to_the_larger_id() {
        let small = ItemId(Uuid::from_u128(1));
        let large = ItemId(Uuid::from_u128(2));
        let arms = [vec![small], vec![large]];
        let merged = rrf(&arms);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].0, large, "the tie falls back to the larger id");
        assert_eq!(merged[0].1, merged[1].1, "the scores are equal");
    }
}
