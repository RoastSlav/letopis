//! The numbered list (rule R12): the search hits first, then the open actionable items
//! that are awake, deduplicated and cut to the cap, numbered from 1 — and each one's
//! line as the model sees it.

use super::NumberedItem;
use crate::deps::Deps;
use crate::error::EngineError;
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind, Provenance};
use letopis_core::ports::{ItemQuery, SearchHit};
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// Most open actionable items to list.
const OPEN_LIMIT: u32 = 25;
/// The most numbered items shown to the model.
const MAX_ITEMS: usize = 40;
/// How much of an item's body goes into its line.
const BODY_CHARS: usize = 150;

/// The numbered list (rule R12): the search hits first, mention-resolved items, then
/// the open actionable items that are awake, deduplicated and cut to [`MAX_ITEMS`],
/// numbered from 1. The model refers to them only by these numbers. The hits are the
/// ones the context's `search_hits` made — the search happens once per capture, never
/// inside here. The hits are marked `(candidate)`: the verdicts are about them — the
/// closest stored items this message may change, repeat, end or pause.
pub(super) async fn numbered_items(
    deps: &Deps,
    hits: &[SearchHit],
    mention_item_ids: &[ItemId],
) -> Result<(Vec<Item>, Vec<NumberedItem>), EngineError> {
    let mut ids: Vec<ItemId> = hits.iter().map(|hit| hit.item).collect();
    ids.extend(mention_item_ids.iter().copied());
    let open = deps
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Intention, ItemKind::Task],
            awake_only: true,
            limit: OPEN_LIMIT,
            ..ItemQuery::default()
        })
        .await?;
    ids.extend(open.iter().map(|item| item.id));
    let mut seen: BTreeSet<ItemId> = BTreeSet::new();
    ids.retain(|id| seen.insert(*id));
    ids.truncate(MAX_ITEMS);
    let candidates: BTreeSet<ItemId> = hits.iter().map(|hit| hit.item).collect();

    let items = deps.store.items_by_id(&ids).await?;
    let project_titles = project_titles(deps, &items).await?;
    let numbered = items
        .iter()
        .enumerate()
        .map(|(index, item)| NumberedItem {
            id: item.id,
            kind: item.kind,
            title: item.title.clone(),
            line: render_line(
                index + 1,
                item,
                &project_titles,
                candidates.contains(&item.id),
            ),
        })
        .collect();
    Ok((items, numbered))
}

/// The project items the `items` point to, deduped in first-seen order: one read for
/// every caller that needs a project's title, kind or sensitivity.
///
/// # Errors
///
/// [`EngineError::Store`] when the read fails.
pub(crate) async fn projects_of(deps: &Deps, items: &[Item]) -> Result<Vec<Item>, EngineError> {
    let mut project_ids: Vec<ItemId> = items.iter().filter_map(|item| item.project).collect();
    let mut seen: HashSet<ItemId> = HashSet::new();
    project_ids.retain(|id| seen.insert(*id));
    Ok(deps.store.items_by_id(&project_ids).await?)
}

/// The titles of the projects the items point to, for their lines.
///
/// # Errors
///
/// [`EngineError::Store`] when the projects cannot be read.
pub(crate) async fn project_titles(
    deps: &Deps,
    items: &[Item],
) -> Result<BTreeMap<ItemId, String>, EngineError> {
    let projects = projects_of(deps, items).await?;
    Ok(projects
        .into_iter()
        .map(|project| (project.id, project.title))
        .collect())
}

/// The line attribute that says who stands behind an item: `inferred` for
/// Letopis's own conclusion, `confirmed` for one the user pressed to confirm, nothing for
/// the rest — what the user said is the plain case.
#[must_use]
pub(crate) fn provenance_attr(item: &Item) -> Option<&'static str> {
    match item.provenance {
        Provenance::Inferred => Some("inferred"),
        Provenance::Confirmed => Some("confirmed"),
        Provenance::Stated | Provenance::Extracted => None,
    }
}

/// The search text for one item: its title and body.
#[must_use]
pub(crate) fn search_text(item: &Item) -> String {
    format!("{} {}", item.title, item.body.trim())
}

/// One numbered line: `[3] task "Call the dentist" (project: Teeth, due 2026-12-10) — body`.
/// A search hit is marked `(candidate)`: the verdicts are about those. A
/// date that comes back shows its rule, its end and its lead time, so an update
/// can keep them.
fn render_line(
    number: usize,
    item: &Item,
    projects: &BTreeMap<ItemId, String>,
    candidate: bool,
) -> String {
    let mut attrs: Vec<String> = Vec::new();
    if candidate {
        attrs.push("candidate".to_string());
    }
    if let Some(project) = item.project
        && let Some(title) = projects.get(&project)
    {
        attrs.push(format!("project: {title}"));
    }
    if let Some(due) = item.due {
        attrs.push(match item.due_time {
            Some(time) => format!("due {due} {}", crate::receipt::format_time_of_day(time)),
            None => format!("due {due}"),
        });
    }
    if let Some(repeat) = item.repeat {
        let mut phrase = repeat.rule.phrase();
        if let Some(end) = repeat.end {
            phrase.push_str(&format!(" until {end}"));
        }
        attrs.push(phrase);
        if let Some(lead) = repeat.lead_days {
            attrs.push(format!(
                "remind {lead} day{} ahead",
                crate::text::plural_s(lead)
            ));
        }
    }
    attrs.extend(provenance_attr(item).map(str::to_string));
    let attrs = if attrs.is_empty() {
        String::new()
    } else {
        format!(" ({})", attrs.join(", "))
    };
    let mut line = format!("[{number}] {} \"{}\"{attrs}", item.kind, item.title);
    let body = item.body.trim();
    if !body.is_empty() {
        let cut: String = body.chars().take(BODY_CHARS).collect();
        line.push_str(&format!(" — {}", cut.replace('\n', " ")));
    }
    line
}

/// Tests of the provenance attribute, shared by the three recall renderers.
#[cfg(test)]
pub(crate) mod provenance_tests {
    use super::*;
    use letopis_core::ids::ItemId;
    use letopis_core::item::{Origin, Sensitivity};

    /// A plain note with the given provenance, for the renderers' tests.
    pub(crate) fn item_with(provenance: Provenance) -> Item {
        let now: jiff::Timestamp = "2026-12-09T08:00:00Z".parse().unwrap();
        Item {
            id: ItemId::new(),
            kind: ItemKind::Note,
            title: "Ivan likes jazz".into(),
            body: String::new(),
            url: None,
            price: None,
            status: ItemKind::Note.default_status(),
            strength: None,
            due: None,
            due_time: None,
            acquired: None,
            warranty_until: None,
            repeat: None,
            waiting_on: None,
            aliases: Vec::new(),
            project: None,
            person: None,
            topics: Vec::new(),
            provenance,
            origin: Origin::Said,
            dormant: false,
            dormant_since: None,
            sensitivity: Sensitivity::Normal,
            captures: Vec::new(),
            created_at: now,
            updated_at: now,
        }
    }

    /// Inferred and confirmed items say so on their line; extracted and stated ones don't.
    pub(crate) fn assert_marks(render: impl Fn(&Item) -> String) {
        assert!(render(&item_with(Provenance::Inferred)).contains("inferred"));
        assert!(render(&item_with(Provenance::Confirmed)).contains("confirmed"));
        for plain in [Provenance::Extracted, Provenance::Stated] {
            let line = render(&item_with(plain));
            assert!(
                !line.contains("inferred") && !line.contains("confirmed"),
                "{line}"
            );
        }
    }

    #[test]
    fn the_numbered_list_line_marks_provenance() {
        assert_marks(|item| render_line(1, item, &BTreeMap::new(), false));
    }
}
