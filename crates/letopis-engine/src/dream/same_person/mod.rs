//! The same-person dream module: pairs of Person items that look like the same
//! person earn a proposal — never an auto-merge, the user decides through the card. The scoring is code only ([`score`]: no model call, no word list — the fold,
//! token overlap, the projects their items sit in, and when they were last
//! mentioned). Above the threshold a [`ProposalKind::SamePerson`](letopis_core::proposal::ProposalKind::SamePerson)
//! proposal goes out with the merge change set ([`merge`]) it would apply; at most
//! [`MAX_NEW_PER_NIGHT`] a night, over at most [`MAX_CANDIDATES`] people with at least
//! one linked item. A rejected pair is never proposed again — the store's dedupe
//! holds, as for every kind.

mod merge;
mod score;

pub use score::Score;

use crate::deps::Deps;
use crate::dream::DreamModule;
use crate::dream::run::{DreamRun, ModuleReport};
use crate::error::EngineError;
use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::error::StoreError;
use letopis_core::ids::{ItemId, RunId};
use letopis_core::item::{Item, ItemKind, ItemStatus};
use letopis_core::ports::ItemQuery;
use letopis_core::proposal::{MAX_SUMMARY_CHARS, NewProposal, ProposalKind};
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// At most this many people a night considers: people with at least
/// one linked item, newest first.
pub const MAX_CANDIDATES: usize = 200;
/// At most this many new same-person proposals a night.
pub const MAX_NEW_PER_NIGHT: usize = 3;

/// One person the night considers: the Person item, the items about them (live or
/// closed, none removed), and when they were last mentioned.
pub struct Candidate {
    /// The Person item.
    pub person: Item,
    /// The items about them — their `person` field is this person — as stored.
    pub items: Vec<Item>,
    /// The latest mention of the person item, `None` when never mentioned.
    pub mentioned: Option<Timestamp>,
}

impl Candidate {
    /// The folded name tokens: the title's and every alias's.
    fn name_tokens(&self) -> BTreeSet<String> {
        score::name_tokens(&self.person.title, &self.person.aliases)
    }

    /// The projects the person's items sit in.
    fn projects(&self) -> BTreeSet<ItemId> {
        self.items.iter().filter_map(|item| item.project).collect()
    }

    /// The person's latest activity: the latest mention of them, else their item's
    /// update time.
    fn activity(&self) -> Timestamp {
        self.mentioned.unwrap_or(self.person.updated_at)
    }
}

/// What the night's pass did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Same-person proposals that went out.
    pub proposed: usize,
    /// Pairs whose proposal was already live or rejected — the store's dedupe.
    pub already: usize,
}

impl Report {
    /// The module's detail line for the night's report; `None` on an empty night.
    #[must_use]
    pub fn detail(&self) -> Option<String> {
        if self.proposed == 0 {
            return None;
        }
        let plural = if self.proposed == 1 { "" } else { "s" };
        Some(format!(
            "proposed {} same-person proposal{plural}",
            self.proposed
        ))
    }
}

/// The same-person service: one nightly pass over `deps`. No model calls — the scoring
/// is code — so the pass spends no budget.
pub struct SamePerson {
    deps: Deps,
    /// The night's run id, recorded on every proposal this pass stores; `None` when the
    /// pass was not part of a dream night.
    source_run: Option<RunId>,
}

impl SamePerson {
    /// A same-person pass over `deps`.
    pub fn new(deps: Deps) -> Self {
        Self {
            deps,
            source_run: None,
        }
    }

    /// Records the night's run id on the proposals this pass stores.
    #[must_use]
    pub fn with_source_run(mut self, run_id: RunId) -> Self {
        self.source_run = Some(run_id);
        self
    }

    /// One nightly pass: tonight's candidates, the pairs over the threshold, best
    /// first, at most [`MAX_NEW_PER_NIGHT`] new proposals. Pairs that already carry an
    /// undecided proposal are skipped; a pair the store refuses (an open or rejected
    /// card for the same evidence — the dedupe) is counted, not an error.
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] with any store failure that is not the dedupe.
    pub async fn run(&self, now: Timestamp) -> Result<Report, EngineError> {
        let deps = &self.deps;
        let candidates = candidates(deps).await?;
        let undecided = undecided_pairs(deps).await?;
        // Every pair over the threshold, with its score.
        let mut scored: Vec<(score::Score, usize, usize)> = Vec::new();
        for (i, a) in candidates.iter().enumerate() {
            for (j, b) in candidates.iter().enumerate().skip(i + 1) {
                if undecided.contains(&pair_key(&a.person.id, &b.person.id)) {
                    continue;
                }
                let pair_score = score_pair(a, b);
                if pair_score.total() >= score::THRESHOLD {
                    scored.push((pair_score, i, j));
                }
            }
        }
        // Best first; the pair's position breaks ties deterministically.
        scored.sort_by(|(sa, ia, ja), (sb, ib, jb)| {
            sb.total()
                .total_cmp(&sa.total())
                .then_with(|| (ia, ja).cmp(&(ib, jb)))
        });
        let mut report = Report::default();
        for (_pair_score, i, j) in scored {
            if report.proposed >= MAX_NEW_PER_NIGHT {
                break; // The cap: the rest waits for the next night.
            }
            match add(deps, &candidates[i], &candidates[j], now, self.source_run).await {
                Ok(()) => report.proposed += 1,
                // The dedupe: an open, deferred or rejected
                // proposal with the same kind and evidence is already live — the pair
                // is not proposed again, and that is the store's rule, not ours.
                Err(EngineError::Store(StoreError::Conflict(_))) => report.already += 1,
                Err(e) => return Err(e),
            }
        }
        Ok(report)
    }
}

/// The pair's score: name similarity 0.5, shared projects 0.3,
/// mentioned close in time 0.2.
fn score_pair(a: &Candidate, b: &Candidate) -> score::Score {
    let name = score::name_similarity(&a.name_tokens(), &b.name_tokens());
    let shared = score::shared_score(a.projects().intersection(&b.projects()).count());
    let gap = (a.activity() - b.activity()).abs();
    let time = score::time_score(Some(gap));
    score::Score::new(name, shared, time)
}

/// Tonight's candidates: the Person items with at least one linked
/// item — an item whose `person` field is them — newest first, at most
/// [`MAX_CANDIDATES`]. The user is never a candidate: the me
/// page and the answer step read the user's item about themselves, and merging the
/// owner away would take the me page with it. One batched read over the people's ids
/// for their items and one for their mentions (the pages module's pattern): no N+1.
async fn candidates(deps: &Deps) -> Result<Vec<Candidate>, EngineError> {
    // The same owner marker the pages module reads: `None` when there is none, or when
    // it names a removed or gone item (the pages module's rule).
    let owner = crate::dream::pages::owner_item(deps).await?;
    let persons = deps
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Person],
            limit: 0,
            ..ItemQuery::default()
        })
        .await?;
    let ids: Vec<ItemId> = persons.iter().map(|person| person.id).collect();
    let mut by_person: BTreeMap<ItemId, Vec<Item>> = BTreeMap::new();
    // An empty id list asks nothing: with no Person items there is nothing to look up,
    // and the read never touches the whole table.
    if !ids.is_empty() {
        for item in deps
            .store
            .list_items(&ItemQuery {
                persons: ids.clone(),
                // Closed items belong to their person too; removed ones do not.
                include_closed: true,
                limit: 0,
                ..ItemQuery::default()
            })
            .await?
        {
            if item.status == ItemStatus::Removed {
                continue;
            }
            if let Some(person) = item.person {
                by_person.entry(person).or_default().push(item);
            }
        }
    }
    let mut mentioned: BTreeMap<ItemId, Timestamp> = BTreeMap::new();
    for stat in deps.store.mention_stats(&ids).await? {
        mentioned
            .entry(stat.item)
            .and_modify(|at| *at = (*at).max(stat.latest))
            .or_insert(stat.latest);
    }
    let mut out: Vec<Candidate> = Vec::new();
    for person in persons {
        // The user is out of the pairs entirely.
        if owner == Some(person.id) {
            continue;
        }
        // A person with no linked item is not a candidate: there is nothing to merge.
        // The ids are unique in `persons`, so removing takes each entry once.
        let Some(items) = by_person.remove(&person.id) else {
            continue;
        };
        let mentioned = mentioned.get(&person.id).copied();
        out.push(Candidate {
            person,
            items,
            mentioned,
        });
        if out.len() >= MAX_CANDIDATES {
            break; // Newest first already (the list order): the rest waits.
        }
    }
    Ok(out)
}

/// The pairs that already carry an undecided same-person proposal (open or deferred):
/// the night skips them instead of scoring for a card that cannot go out twice.
async fn undecided_pairs(deps: &Deps) -> Result<HashSet<(ItemId, ItemId)>, EngineError> {
    let mut out: HashSet<(ItemId, ItemId)> = HashSet::new();
    for proposal in deps
        .store
        .undecided_proposals(ProposalKind::SamePerson)
        .await?
    {
        if proposal.evidence.len() == 2 {
            out.insert(pair_key(&proposal.evidence[0], &proposal.evidence[1]));
        }
    }
    Ok(out)
}

/// The pair key: the two ids in one order, whatever the evidence order was.
fn pair_key(a: &ItemId, b: &ItemId) -> (ItemId, ItemId) {
    if a <= b { (*a, *b) } else { (*b, *a) }
}

/// One pair's proposal: the merge change set ([`merge`]), the card's line, the strictest
/// sensitivity of the two, and the evidence — the two Person items. `source_run`
/// is the night's run id, recorded on the proposal.
async fn add(
    deps: &Deps,
    a: &Candidate,
    b: &Candidate,
    now: Timestamp,
    source_run: Option<RunId>,
) -> Result<(), EngineError> {
    let (kept, removed) = merge::pick(a, b);
    let proposal = NewProposal {
        kind: ProposalKind::SamePerson,
        summary: summary(&kept.person.title, &removed.person.title),
        evidence: vec![a.person.id, b.person.id],
        change: merge::change(kept, removed),
        sensitivity: kept.person.sensitivity.stricter(removed.person.sensitivity),
        source_run,
    };
    proposal
        .validate()
        .map_err(|e| EngineError::Invalid(e.to_string()))?;
    deps.store.add_proposal(proposal, now).await?;
    Ok(())
}

/// The card's line: both titles in plain words, cut char-safely to the cap (R13). The
/// wording is the module's own; the card renders it like every other proposal's.
#[must_use]
pub fn summary(kept: &str, removed: &str) -> String {
    let full = format!("\"{kept}\" and \"{removed}\" look like the same person — merge?");
    full.chars().take(MAX_SUMMARY_CHARS).collect()
}

/// The same-person module: a dream module like the others, after tidy,
/// knowledge, summaries and pages.
#[derive(Debug, Default)]
pub struct SamePersonModule;

impl SamePersonModule {
    /// A same-person module.
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl DreamModule for SamePersonModule {
    /// The module's name in the report.
    fn name(&self) -> &'static str {
        "same_person"
    }

    /// None: the scoring is code only — no model call, no budget, no repair.
    fn min_calls(&self) -> u32 {
        0
    }

    /// Runs one pass over the run's deps and clock.
    ///
    /// # Errors
    ///
    /// Whatever [`SamePerson::run`] reports: a store outage.
    async fn run(&self, ctx: &mut DreamRun) -> Result<ModuleReport, EngineError> {
        let report = SamePerson::new(ctx.deps().clone())
            .with_source_run(ctx.run_id())
            .run(ctx.now())
            .await?;
        Ok(ModuleReport {
            detail: report.detail(),
        })
    }
}
