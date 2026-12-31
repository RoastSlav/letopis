//! The warranty line of the morning message: a Thing whose warranty ends
//! within 30 days is mentioned **once** — the mention is remembered by a stored marker
//! in the `kv` table, the state itself, never re-derived from time. A Thing outside the
//! window, a Thing already mentioned, or a Thing whose warranty ended rides no line.

use crate::deps::Deps;
use crate::error::EngineError;
use jiff::Span;
use jiff::civil::Date;
use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::ports::ItemQuery;

/// The window: a warranty ending within this many days is mentioned (the user's call:
/// 30 days).
const WINDOW_DAYS: i64 = 30;
/// The `kv` key prefix of the mentioned warranties:
/// `morning:warranty:<item_id>:<warranty_until>` — written when the morning message
/// actually went out. The marker is the state: a Thing is mentioned once per warranty
/// end date, never re-derived from time.
pub(crate) const MENTIONED_PREFIX: &str = "morning:warranty:";
/// How many warranty lines the message shows at most; past that, "…and N more".
pub(crate) const MAX_LINES: usize = 5;
/// How many newest mentioned keys are kept; older ones are deleted.
const RETAINED_MENTIONED: usize = 50;

/// One warranty the morning can mention: the Thing, its warranty end date, and whether
/// it is private.
#[derive(Debug)]
pub(crate) struct Warranty {
    /// The Thing whose warranty ends.
    pub item_id: ItemId,
    /// The Thing's title, as the line shows it.
    pub title: String,
    /// Until when the warranty runs.
    pub until: Date,
    /// Whether the Thing is `Sensitive` (the line stays off the push).
    pub private: bool,
}

/// Collects the warranties of `today`: the live Things whose warranty ends within
/// [`WINDOW_DAYS`] days and that no earlier morning mentioned, soonest first. A
/// warranty that already ended is not "ending within 30 days" and rides no line. A
/// `kv` read that fails logs and lists the Thing anyway — a duplicate line beats a
/// missed warranty.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub(crate) async fn collect(deps: &Deps, today: Date) -> Result<Vec<Warranty>, EngineError> {
    let items = deps
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Thing],
            ..ItemQuery::default()
        })
        .await?;
    let Some(window_end) = today.checked_add(Span::new().days(WINDOW_DAYS)).ok() else {
        return Ok(Vec::new());
    };
    let mut out: Vec<Warranty> = Vec::new();
    for item in items {
        let Some(until) = item.warranty_until else {
            continue;
        };
        if until < today || until > window_end {
            continue;
        }
        let key = mentioned_key(item.id, until);
        match deps.store.kv_get(&key).await {
            Ok(Some(_)) => continue, // Mentioned with an earlier morning.
            Ok(None) => {}
            Err(e) => tracing::warn!(
                error = %e, key,
                "could not check the mentioned warranties; listing anyway"
            ),
        }
        out.push(Warranty {
            item_id: item.id,
            title: item.title.clone(),
            until,
            private: item.sensitivity == Sensitivity::Sensitive,
        });
    }
    out.sort_by(|a, b| {
        a.until
            .cmp(&b.until)
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.item_id.cmp(&b.item_id))
    });
    Ok(out)
}

/// One warranty line: "- Laser printer (warranty ends 2027-01-02, in 25
/// days)", capped at the morning's [`LINE_CAP`](super::LINE_CAP) characters,
/// char-safely.
pub(crate) fn line(warranty: &Warranty, today: Date) -> String {
    let days = (warranty.until - today).get_days();
    let when = if days <= 0 {
        "today".to_string()
    } else {
        format!("in {days} day{}", crate::text::plural_s(days))
    };
    let mut text = format!(
        "- {} (warranty ends {}, {when})",
        warranty.title, warranty.until
    );
    if text.chars().count() > super::LINE_CAP {
        text = text.chars().take(super::LINE_CAP).collect();
    }
    text
}

/// The `kv` key that records `item`'s warranty ending on `until` as mentioned:
/// `morning:warranty:<item_id>:<warranty_until>`.
fn mentioned_key(item: ItemId, until: Date) -> String {
    format!("{MENTIONED_PREFIX}{item}:{until}")
}

/// Records the warranties the morning message showed as mentioned, so the
/// same warranty is never listed twice. The pairs are the ones [`collect`] returned
/// and [`Morning::render`](super::Morning::render) capped into the message — not a
/// fresh collection — so a Thing filed after the message went out is still listed the
/// next morning: its key was not there when the message went out. Then the oldest
/// mentioned keys are pruned. Failures log, never fatal: a failed mark costs at most a
/// duplicate line tomorrow.
pub(crate) async fn mark_mentioned(deps: &Deps, shown: &[(ItemId, Date)]) {
    for (item, until) in shown {
        let key = mentioned_key(*item, *until);
        let value = serde_json::Value::String(until.to_string());
        if let Err(e) = deps.store.kv_set(&key, &value).await {
            tracing::warn!(error = %e, key, "could not record a mentioned warranty");
        }
    }
    prune(deps).await;
}

/// Keeps the newest [`RETAINED_MENTIONED`] mentioned keys. The keys sort by item id,
/// but the warranty date they carry is what matters, so they are sorted by that date
/// and the oldest dropped; keys without a parsable date are left alone.
async fn prune(deps: &Deps) {
    crate::morning::kv::prune_dated_keys(
        deps,
        MENTIONED_PREFIX,
        RETAINED_MENTIONED,
        "could not list the mentioned warranties",
        "could not delete an old mentioned warranty",
    )
    .await;
}
