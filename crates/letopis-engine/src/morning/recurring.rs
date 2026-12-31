//! The recurring half of the morning message: dates that come back — a
//! birthday, a name day, a renewal — listed on the day itself and inside
//! their lead window, once per occurrence. The code never sorts items into
//! categories: every item carries its own rule, lead time and anchor date,
//! and this module only computes with them.

use crate::deps::Deps;
use crate::error::EngineError;
use jiff::Span;
use jiff::civil::Date;
use letopis_core::change::Relation;
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind};
use letopis_core::ports::ItemQuery;
use std::collections::BTreeMap;

/// The `kv` key prefix of the announced recurring lines:
/// `recurring:announced:<item_id>:<occurrence>`. Written when the morning
/// message actually went out, so the same occurrence is listed once. The
/// window — not the exact day — is what keeps an item filed mid-window
/// listed: its key was not there when earlier mornings went out.
pub(crate) const ANNOUNCED_PREFIX: &str = "recurring:announced:";
/// How many "Coming up" lines the message shows at most; past that,
/// "…and N more".
pub(crate) const MAX_UPCOMING: usize = 5;
/// How many newest announced keys are kept; older ones are deleted.
const RETAINED_ANNOUNCED: usize = 50;

/// One recurring date the morning can list: the item, its next occurrence,
/// and the ideas saved for its person.
#[derive(Debug)]
pub(crate) struct Upcoming {
    /// The item whose date comes back.
    pub item: Item,
    /// The next occurrence: today itself, or a day inside the lead window.
    pub next: Date,
    /// The ideas saved for the item's person (`For` links pointing at them),
    /// 0 when it has none or no person.
    pub ideas_saved: usize,
}

/// The recurring dates of one morning: the ones whose occurrence is today,
/// and the ones inside their lead window that have not been announced yet.
#[derive(Debug)]
pub(crate) struct Recurring {
    /// Items whose occurrence is today — the due-day lines.
    pub due_today: Vec<Upcoming>,
    /// Items inside their lead window, not yet announced, soonest first.
    pub upcoming: Vec<Upcoming>,
}

impl Recurring {
    /// Whether there is no recurring date to list.
    pub(crate) fn is_empty(&self) -> bool {
        self.due_today.is_empty() && self.upcoming.is_empty()
    }
}

/// Collects the recurring dates for `today`: the awake live items of
/// the anchor kinds that repeat, their past anchors rolled over to the next
/// occurrence. An occurrence today is a due-day line; one inside the item's
/// lead window (its `lead_days`, else the default) that no earlier morning
/// announced is a "Coming up" line. A `kv` read that fails logs and lists the
/// item anyway — a duplicate line beats a missed birthday.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub(crate) async fn collect(deps: &Deps, today: Date) -> Result<Recurring, EngineError> {
    let items = deps
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Task, ItemKind::Event, ItemKind::Intention],
            awake_only: true,
            ..ItemQuery::default()
        })
        .await?;
    let mut ideas: BTreeMap<ItemId, usize> = BTreeMap::new();
    let mut due_today: Vec<Upcoming> = Vec::new();
    let mut upcoming: Vec<Upcoming> = Vec::new();
    for item in items {
        let Some(repeat) = item.repeat else {
            continue;
        };
        let Some(next) = item.next_occurrence(today) else {
            continue;
        };
        if next == today {
            let ideas_saved = ideas_saved_for(deps, item.person, &mut ideas).await?;
            due_today.push(Upcoming {
                item,
                next,
                ideas_saved,
            });
            continue;
        }
        // Inside the lead window: the item's own lead time, else the default.
        let lead = i64::from(repeat.lead_days());
        let Some(window_end) = today.checked_add(Span::new().days(lead)).ok() else {
            continue;
        };
        if next > window_end {
            continue;
        }
        let key = announced_key(item.id, next);
        match deps.store.kv_get(&key).await {
            Ok(Some(_)) => continue, // Announced with an earlier morning.
            Ok(None) => {}
            Err(e) => tracing::warn!(
                error = %e, key,
                "could not check the announced recurring dates; listing anyway"
            ),
        }
        let ideas_saved = ideas_saved_for(deps, item.person, &mut ideas).await?;
        upcoming.push(Upcoming {
            item,
            next,
            ideas_saved,
        });
    }
    upcoming.sort_by(|a, b| {
        a.next
            .cmp(&b.next)
            .then_with(|| a.item.title.cmp(&b.item.title))
            .then_with(|| a.item.id.cmp(&b.item.id))
    });
    Ok(Recurring {
        due_today,
        upcoming,
    })
}

/// The ideas saved for a person: the incoming `For` links — the relation's own
/// doc is "a gift idea for a person" (structure, never a
/// fixed topic) — counting only the live, awake ideas (a
/// bought, done, removed or dormant idea is not something to remind the user
/// of). One read of the links plus one batch read of the items per person,
/// cached within the collection. `None` (no person) counts 0.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
async fn ideas_saved_for(
    deps: &Deps,
    person: Option<ItemId>,
    cache: &mut BTreeMap<ItemId, usize>,
) -> Result<usize, EngineError> {
    let Some(person) = person else {
        return Ok(0);
    };
    if let Some(count) = cache.get(&person) {
        return Ok(*count);
    }
    // The ideas point at the person (For); `links` reads both directions, so
    // the incoming ones are the ones whose target is the person.
    let ideas: Vec<ItemId> = deps
        .store
        .links(person)
        .await?
        .into_iter()
        .filter(|link| link.relation == Relation::For && link.to == person)
        .map(|link| link.from)
        .collect();
    let count = deps
        .store
        .items_by_id(&ideas)
        .await?
        .into_iter()
        .filter(|item| item.status.is_live() && !item.dormant)
        .count();
    cache.insert(person, count);
    Ok(count)
}

/// The `kv` key that records `item`'s occurrence on `occurrence` as
/// announced: `recurring:announced:<item_id>:<occurrence>`.
pub(crate) fn announced_key(item: ItemId, occurrence: Date) -> String {
    format!("{ANNOUNCED_PREFIX}{item}:{occurrence}")
}

/// One recurring line: "- title (today)" on the day itself, "- title in
/// N days" inside the lead window, each with the ideas suffix when the date is
/// about a person with ideas saved for them, capped at the morning's
/// [`LINE_CAP`](super::LINE_CAP) characters, char-safely.
pub(crate) fn line(title: &str, when: &str, ideas_saved: usize) -> String {
    let mut text = format!("- {title} {when}");
    if ideas_saved > 0 {
        let plural = crate::text::plural_s(ideas_saved);
        text.push_str(&format!(" — {ideas_saved} idea{plural} saved for them"));
    }
    if text.chars().count() > super::LINE_CAP {
        text = text.chars().take(super::LINE_CAP).collect();
    }
    text
}

/// How many days a coming occurrence is away: "in 14 days", "in 1 day".
pub(crate) fn days_away(next: Date, today: Date) -> String {
    let days = (next - today).get_days();
    format!("in {days} day{}", crate::text::plural_s(days))
}

/// Records the recurring pairs the morning message showed as announced,
/// so the same occurrence is never listed twice. The
/// pairs are the ones [`collect`] returned and [`Morning::render`](super::Morning::render)
/// capped into the message — not a fresh collection — so an item filed after
/// the message went out is still listed the next morning: its key was not
/// there when the message went out. Then the oldest announced keys are
/// pruned. Failures log, never fatal: a failed mark costs at most a duplicate
/// line tomorrow.
pub(crate) async fn mark_announced(deps: &Deps, today: Date, shown: &[(ItemId, Date)]) {
    for (item, occurrence) in shown {
        let key = announced_key(*item, *occurrence);
        let value = serde_json::Value::String(today.to_string());
        if let Err(e) = deps.store.kv_set(&key, &value).await {
            tracing::warn!(error = %e, key, "could not record an announced recurring date");
        }
    }
    prune(deps).await;
}

/// Keeps the newest [`RETAINED_ANNOUNCED`] announced keys. The keys sort by
/// item id, but the occurrence date they carry is what matters, so they are
/// sorted by that date and the oldest dropped; keys without a parsable date
/// are left alone.
async fn prune(deps: &Deps) {
    crate::morning::kv::prune_dated_keys(
        deps,
        ANNOUNCED_PREFIX,
        RETAINED_ANNOUNCED,
        "could not list the announced recurring dates",
        "could not delete an old announced recurring date",
    )
    .await;
}
