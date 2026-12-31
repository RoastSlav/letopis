//! The recall pipeline: search, then — when a
//! reranker is configured and answers — rerank the top candidates and multiply in the
//! small boosts. With no reranker the search order stands and no boost is applied: a
//! recency or focus boost on its own would turn the ranking into a recency sort.
//!
//! The pipeline wraps the two recall surfaces — the filing context's
//! search and the answer context's. The check step, the tidy pass and the dreaming
//! modules search plain: they work over what a step just changed, not over recall.

use crate::deps::Deps;
use crate::error::EngineError;
use crate::focus::{DEFAULT_DAYS, FocusSignal};
use jiff::Timestamp;
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, Sensitivity};
use letopis_core::model::{ModelRequest, RerankInput, RerankScore, Role};
use letopis_core::ports::{SearchHit, SearchQuery};
use std::collections::{BTreeMap, BTreeSet};

/// The most hits a rerank call sees ("the top ~50").
pub const RERANK_CANDIDATES: usize = 50;
/// How much of an item's text a rerank document carries: the title, then the head of
/// the body, one line, capped (rule R13 caps every model string).
const DOCUMENT_CHARS: usize = 500;
/// The recency swing, ±10%.
const RECENCY_SWING: f64 = 0.10;
/// The recency window: the swing is linear over 365 days.
const RECENCY_DAYS: f64 = 365.0;
/// The evidence swing, capped at ±5%.
const EVIDENCE_SWING: f64 = 0.05;
/// The mention count that reaches the evidence cap: five mentions and more all get the
/// full +5%.
const EVIDENCE_MENTIONS_CAP: u32 = 5;
/// The focus swing cap: at most +10%, so an off-topic recent item can't jump ahead of
/// an item more relevant than it.
const FOCUS_SWING: f64 = 0.10;
/// Seconds in a day, for turning an age into days.
const SECONDS_PER_DAY: f64 = 86_400.0;

/// Searches `query`, then reranks and boosts when a reranker answers.
/// `base_sensitivity` is the caller's own (the capture's); the rerank call goes at the
/// strictest of that and every shown item's — the router keeps `Sensitive` off
/// cloud providers, the same rule as every other call. The rerank scores are min-max
/// normalised to [0,1] before the boosts read them. With no reranker
/// configured — or one that fails or answers nonsense — the search order stands
/// unchanged and no boost is applied.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while searching or reading.
pub async fn search(
    deps: &Deps,
    query: &SearchQuery,
    base_sensitivity: Sensitivity,
) -> Result<Vec<SearchHit>, EngineError> {
    let hits = deps.store.search_items(query).await?;
    let ids: Vec<ItemId> = hits.iter().map(|hit| hit.item).collect();
    let mut items = deps.store.items_by_id(&ids).await?;
    let mut hits = hits;
    // Closed items stay out of recall (a superseded or ended item stays
    // out of the answer search but keeps its history). Both stores hide every closed
    // status in the search itself; the filter stays as a harmless guard for the
    // date and kind paths. `include_closed` asks for them, and then they stay in.
    if !query.include_closed {
        items.retain(|item| item.status.is_live());
        let live: BTreeSet<ItemId> = items.iter().map(|item| item.id).collect();
        hits.retain(|hit| live.contains(&hit.item));
    }
    if hits.len() <= 1 {
        return Ok(hits);
    }
    // The rerank request shows stored text: at the strictest sensitivity of everything
    // in it (the README's rule — every shown item, person, project and stored text).
    let mut sensitivity = base_sensitivity;
    for item in &items {
        sensitivity = sensitivity.stricter(item.sensitivity);
    }
    let Some(scores) = rerank(deps, &query.text, &items, sensitivity).await else {
        return Ok(hits); // no reranker (or none that answered): the order stands.
    };
    // Min-max to [0,1] before the boosts: rerank scores are logits and
    // can be negative, and a multiplicative boost on a negative score moves it the
    // wrong way — ×1.1 on −1 makes it worse, not better. Normalising first keeps every
    // boost in the right direction.
    let scores = normalise(&scores);
    // The boosts: multiplicative and small, and
    // only now — with a reranker answering. The focus factor is capped, so an off-topic
    // recent item can't jump ahead of an item more relevant than it.
    let now = deps.clock.now();
    let focus = FocusSignal::recent(deps, now, DEFAULT_DAYS).await?;
    // The mentions: the evidence count and the latest mention time — recency is
    // read from the latest mention, not from creation:
    // an observation aged from its oldest source would score as old forever.
    let mentioned: BTreeMap<ItemId, (u32, Timestamp)> = deps
        .store
        .mention_stats(&ids)
        .await?
        .into_iter()
        .map(|stat| (stat.item, (stat.count, stat.latest)))
        .collect();
    let by_id: BTreeMap<ItemId, &Item> = items.iter().map(|item| (item.id, item)).collect();
    // The scores belong to the documents, which were built from `items` in order
    // (`scores.len()` is the reranked count, validated in `rerank`). Map each item id to
    // its own score so a hit pairs with its score **by id**, not by position: a hit whose
    // item the store no longer has, or an `items_by_id` order that ever differs from the
    // hit order, must not shift scores onto the wrong items.
    let score_by_id: BTreeMap<ItemId, f64> = items
        .iter()
        .zip(&scores)
        .map(|(item, score)| (item.id, *score))
        .collect();
    let mut candidates: Vec<(ItemId, f64)> = Vec::new();
    // Hits the reranker did not score (beyond the candidate cut) keep their relative
    // place, below all of them: their scores were never compared.
    let mut unscored: Vec<ItemId> = Vec::new();
    for hit in &hits {
        let Some(item) = by_id.get(&hit.item) else {
            continue; // a hit whose item the store no longer has: it drops out.
        };
        let Some(score) = score_by_id.get(&hit.item) else {
            unscored.push(hit.item);
            continue;
        };
        let (count, latest) = mentioned
            .get(&hit.item)
            .map(|(count, latest)| (*count, Some(*latest)))
            .unwrap_or((0, None));
        let boost = recency_factor(item, latest, now)
            * evidence_factor(count)
            * focus_factor(focus.score(item));
        candidates.push((hit.item, *score * boost));
    }
    candidates.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let floor = candidates
        .iter()
        .map(|(_, score)| *score)
        .fold(0.0, f64::min);
    let mut out: Vec<SearchHit> = Vec::with_capacity(hits.len());
    for (item, score) in candidates {
        out.push(SearchHit {
            item,
            score: score as f32,
        });
    }
    for (offset, item) in unscored.iter().enumerate() {
        out.push(SearchHit {
            item: *item,
            score: (floor - f64::from(offset as u32 + 1) * 1e-6) as f32,
        });
    }
    Ok(out)
}

/// One rerank call over the top [`RERANK_CANDIDATES`] items, in search order. `None`
/// when no reranker is configured, the call fails, or the scores don't parse: a search
/// never fails because reranking is down — the same rule as the query vector.
async fn rerank(
    deps: &Deps,
    query: &str,
    items: &[Item],
    sensitivity: Sensitivity,
) -> Option<Vec<f32>> {
    let take = items.len().min(RERANK_CANDIDATES);
    if take == 0 {
        return None;
    }
    let input = RerankInput {
        query: query.to_string(),
        documents: items.iter().take(take).map(document_text).collect(),
    };
    let user = serde_json::to_string(&input).ok()?;
    let request = ModelRequest {
        role: Role::Rerank,
        system: String::new(),
        user,
        images: Vec::new(),
        json: false,
        reasoning: false,
        sensitivity,
    };
    let response = match deps.models.complete(request).await {
        Ok(response) => response,
        Err(e) => {
            tracing::debug!(error = %e, "no reranker answered; the search order stands");
            return None;
        }
    };
    let scores: Vec<RerankScore> = match serde_json::from_str(&response.text) {
        Ok(scores) => scores,
        Err(e) => {
            tracing::warn!(error = %e, "the rerank reply was not valid; the search order stands");
            return None;
        }
    };
    // R13: the scores are data — validate them before they reorder anything: one score
    // per document, each index in range, no repeats, every score finite.
    if scores.len() != take {
        tracing::warn!(
            got = scores.len(),
            want = take,
            "the reranker answered with the wrong number of scores; the search order stands"
        );
        return None;
    }
    let mut ordered: Vec<Option<f32>> = vec![None; take];
    for score in &scores {
        if score.index >= take || !score.score.is_finite() || ordered[score.index].is_some() {
            tracing::warn!("a rerank score is out of range or repeated; the search order stands");
            return None;
        }
        ordered[score.index] = Some(score.score);
    }
    Some(ordered.into_iter().flatten().collect())
}

/// Min-max normalisation to [0,1]: the rerank scores are logits and can
/// be negative, so they are mapped onto the unit interval before the multiplicative
/// boosts read them — `best` becomes 1, `worst` becomes 0, and every boost in between
/// moves an item the right way. Equal scores carry no information to separate them, so
/// they all take the midpoint.
fn normalise(scores: &[f32]) -> Vec<f64> {
    let min = scores.iter().copied().fold(f32::INFINITY, f32::min);
    let max = scores.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let span = f64::from(max) - f64::from(min);
    if span <= f64::EPSILON {
        return vec![0.5; scores.len()];
    }
    scores
        .iter()
        .map(|score| (f64::from(*score) - f64::from(min)) / span)
        .collect()
}

/// The recency factor: ±10%, linear over 365
/// days — a fresh item gets +10%, one older than a year −10%. The age is the **latest
/// mention** when there is one, and the item's own last change otherwise (never the
/// creation date: a restated old want is fresh again).
fn recency_factor(item: &Item, latest: Option<Timestamp>, now: Timestamp) -> f64 {
    let at = latest.unwrap_or(item.updated_at);
    let age_days = (now - at).as_secs_f64().max(0.0) / SECONDS_PER_DAY;
    1.0 + RECENCY_SWING * (1.0 - 2.0 * (age_days / RECENCY_DAYS).clamp(0.0, 1.0))
}

/// The evidence factor: a want mentioned five times
/// outranks a one-off, by at most +5% — the count is capped at [`EVIDENCE_MENTIONS_CAP`].
fn evidence_factor(count: u32) -> f64 {
    let capped = f64::from(count.min(EVIDENCE_MENTIONS_CAP));
    1.0 + EVIDENCE_SWING * capped / f64::from(EVIDENCE_MENTIONS_CAP)
}

/// The focus factor, capped at +10%: recent relatedness lifts an item a
/// little, never enough to jump ahead of an item more relevant than it.
fn focus_factor(related: f64) -> f64 {
    1.0 + FOCUS_SWING * related.clamp(0.0, 1.0)
}

/// One rerank document: the item's title and the head of its body, one line, capped.
fn document_text(item: &Item) -> String {
    let mut text = item.title.clone();
    let body = item.body.trim();
    if !body.is_empty() {
        text.push_str(" — ");
        text.push_str(&body.replace('\n', " "));
    }
    text.chars().take(DOCUMENT_CHARS).collect()
}
