//! The `look_up` tool: searches the knowledge. The time window rides here: the model
//! reads the question and answers what period it is about with structured `since`/`until`
//! dates in its arguments (validated in [`super::window`]), and the search filters on
//! them. No words are read from the question.

use super::{Tool, ToolCtx, raise, string_arg};
use crate::item_line::{item_line_with_first_mark, project_titles};
use crate::tools::window;
use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemStatus};
use letopis_core::ports::{ItemQuery, SearchQuery};
use serde_json::Value;

/// How many items `look_up` returns.
const LOOK_UP_LIMIT: u32 = 8;
/// How many rows one read of a changed list holds: one more than the
/// largest count the cut line names, so "more than 200" is exact.
const CHANGED_SCAN_LIMIT: u32 = 201;
/// How many of them the result shows, newest change first.
const CHANGED_SHOWN_LIMIT: usize = 20;
/// The largest count the cut line names exactly; above it the line says "more than".
const CHANGED_COUNT_LIMIT: usize = 200;

/// Searches the knowledge: `look_up {"query": str, "since"?: "YYYY-MM-DD",
/// "until"?: "YYYY-MM-DD"}`.
#[derive(Debug, Default)]
pub struct LookUp;

#[async_trait]
impl Tool for LookUp {
    fn name(&self) -> &str {
        "look_up"
    }

    fn describe(&self) -> &str {
        "look_up {\"query\"?: str, \"since\"?: \"YYYY-MM-DD\", \"until\"?: \
         \"YYYY-MM-DD\", \"closed\"?: true, \"changed\"?: true} — search Letopis \
         knowledge. With \"changed\": true the window bounds when items last \
         changed (closed items included, newest change first) and \"query\" is \
         optional/ignored — use it for \"what changed / what did I do\" \
         questions. Without \"changed\", \"query\" is required and the window \
         bounds when items were said. \"since\"/\"until\" are local dates (the \
         whole days, inclusive). \"closed\": true also searches items that are \
         done, dropped or decided. Returns numbered lines like the knowledge below; \
         a changed-mode line says `added` or `changed`, and when the list is cut \
         the result says so — tell the owner"
    }

    async fn call(&self, args: &Value, ctx: &ToolCtx) -> Result<String, String> {
        let changed = args
            .get("changed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let query = if changed {
            args.get("query")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string()
        } else {
            string_arg(args, "query")?
        };
        // The window: the model's structured dates, validated against
        // the user's zone and today. A bad window is an error the model sees (the call
        // still counts) — never a silent drop.
        let date_window = window::parse(args, ctx.deps.clock.now(), &ctx.deps.clock.time_zone())?;
        let (since, until) = date_window
            .map(|win| (win.since, win.until))
            .unwrap_or((None, None));

        let mut leading = String::new();
        let mut trailing = String::new();
        let mut marked = false;
        let items = if changed {
            marked = true;
            // Changed mode: the window is the filter, not the query. One bounded read of
            // the window with the removed ones left out by the query itself, so a page of
            // them cannot fill the read and hide the older live ones.
            let (listed, total) = changed_read(
                ctx,
                ItemQuery {
                    include_closed: true,
                    updated_since: since,
                    updated_before: until,
                    ..ItemQuery::default()
                },
            )
            .await?;
            if listed.is_empty() && (since.is_some() || until.is_some()) {
                let (all, all_total) = changed_read(
                    ctx,
                    ItemQuery {
                        include_closed: true,
                        ..ItemQuery::default()
                    },
                )
                .await?;
                if !all.is_empty() {
                    leading = "nothing in that window; unfiltered results:\n".to_string();
                    if all_total > CHANGED_SHOWN_LIMIT {
                        trailing =
                            cut_line(all_total, "stored items; ask for a window to see others");
                    }
                }
                all
            } else {
                if total > CHANGED_SHOWN_LIMIT {
                    trailing = cut_line(
                        total,
                        "changed in this window; ask for a shorter window to see the others",
                    );
                }
                listed
            }
        } else {
            // "closed": true asks for the items that are done, dropped or decided.
            let include_closed = args.get("closed").and_then(Value::as_bool).unwrap_or(false);
            // The query vector at the answer's current sensitivity.
            let sensitivity = *ctx
                .sensitivity
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let embedding = crate::embed::query_vector(&ctx.deps, &query, sensitivity).await;
            let mut hits = ctx
                .deps
                .store
                .search_items(&SearchQuery {
                    text: query.to_string(),
                    embedding: embedding.clone(),
                    limit: LOOK_UP_LIMIT,
                    since,
                    until,
                    include_closed,
                    ..SearchQuery::default()
                })
                .await
                .map_err(|e| e.to_string())?;
            // A window with nothing in it reruns unfiltered, and the result says so.
            let mut note = String::new();
            if hits.is_empty() && (since.is_some() || until.is_some()) {
                hits = ctx
                    .deps
                    .store
                    .search_items(&SearchQuery {
                        text: query.to_string(),
                        embedding,
                        limit: LOOK_UP_LIMIT,
                        include_closed,
                        ..SearchQuery::default()
                    })
                    .await
                    .map_err(|e| e.to_string())?;
                if !hits.is_empty() {
                    note = "nothing in that window; unfiltered results:\n".to_string();
                }
            }
            let ids: Vec<ItemId> = hits.iter().map(|hit| hit.item).collect();
            let mut items = ctx
                .deps
                .store
                .items_by_id(&ids)
                .await
                .map_err(|e| e.to_string())?;
            if include_closed {
                items.retain(|item| item.status != ItemStatus::Removed);
            } else {
                items.retain(|item| item.status.is_live());
            }
            if !note.is_empty() {
                leading = note;
            }
            items
        };

        if items.is_empty() {
            return Ok("nothing stored matches that query.".to_string());
        }
        for item in &items {
            raise(ctx, item.sensitivity);
        }
        let projects = project_titles(&ctx.deps, &items)
            .await
            .map_err(|e| e.to_string())?;
        let tz = ctx.deps.clock.time_zone();
        let mut out = format!(
            "{leading}{}",
            items
                .iter()
                .enumerate()
                .map(|(index, item)| {
                    let mark = marked.then(|| window_mark(item, since, until));
                    format!(
                        "[{}] {}",
                        index + 1,
                        item_line_with_first_mark(item, &projects, &tz, mark)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        );
        out.push_str(&trailing);
        Ok(out)
    }
}

/// One bounded read of a changed list: the newest [`CHANGED_SHOWN_LIMIT`] items and how
/// many the read held. The removed ones are left out by the query itself, before the
/// limit, so a page of them cannot fill the read and hide the older
/// items behind it. `total` is the read's size: at [`CHANGED_SCAN_LIMIT`] there may be
/// more behind it.
async fn changed_read(ctx: &ToolCtx, mut query: ItemQuery) -> Result<(Vec<Item>, usize), String> {
    query.limit = CHANGED_SCAN_LIMIT;
    query.without_removed = true;
    let mut listed = ctx
        .deps
        .store
        .list_items(&query)
        .await
        .map_err(|e| e.to_string())?;
    let total = listed.len();
    listed.truncate(CHANGED_SHOWN_LIMIT);
    Ok((listed, total))
}

/// The line that ends a cut list: how many of how many, and what to ask for. `total` is
/// the count the read held; above [`CHANGED_COUNT_LIMIT`] the count says "more than",
/// because the read is bounded.
fn cut_line(total: usize, rest: &str) -> String {
    let count = if total > CHANGED_COUNT_LIMIT {
        format!("more than {CHANGED_COUNT_LIMIT}")
    } else {
        total.to_string()
    };
    format!("\n({CHANGED_SHOWN_LIMIT} of {count} {rest})")
}

/// Whether a changed-mode line says `added` — the item was created inside the window —
/// or `changed`, it only changed there. With no window at all nothing lies "in" one, so
/// every line says `changed`.
fn window_mark(item: &Item, since: Option<Timestamp>, until: Option<Timestamp>) -> &'static str {
    if since.is_none() && until.is_none() {
        return "changed";
    }
    let created = item.created_at;
    let inside =
        since.is_none_or(|start| created >= start) && until.is_none_or(|end| created < end);
    if inside { "added" } else { "changed" }
}

#[cfg(test)]
mod provenance_tests {
    use crate::item_line::item_line;
    use std::collections::BTreeMap;

    #[test]
    fn the_look_up_line_marks_provenance() {
        crate::context::numbered::provenance_tests::assert_marks(|item| {
            format!(
                "[1] {}",
                item_line(item, &BTreeMap::new(), &jiff::tz::TimeZone::UTC)
            )
        });
    }
}
