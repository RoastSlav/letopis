//! The `fetch_links` tool: fetch the stored links of the shown
//! knowledge items by their numbers — one tool call whatever the number of links,
//! drawing from the answer's shared fetch budget. The model decides when links need
//! fetching (the answer prompt's rule), and code
//! fetches exactly what it is told — shown numbers only (rule R12), no word lists
//! anywhere. A price found on a page is stored as the price prefetch always stored
//! it: logged, undoable, kind [`RunKind::Answer`], never overwriting a price the
//! user stated ([`crate::answer::prices::store_prices`]); a price found for an item
//! that is not live is reported, not stored.

use super::MAX_FETCHES_PER_ANSWER;
use super::{Tool, ToolCtx};
use crate::answer::prices;
use async_trait::async_trait;
use letopis_core::error::FetchError;
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, Sensitivity};
use serde_json::Value;
use std::collections::BTreeMap;

/// The item numbers to fetch: every shown item, or exactly the given ones.
enum Selection {
    /// Every shown item, in the order shown.
    All,
    /// The given numbers, in the order given, without repeats.
    Numbers(Vec<usize>),
}

/// Parses the tool's `numbers` argument: an array of item numbers or `"all"`. A
/// number outside the shown list is refused here, before anything is fetched (the
/// same shape as `show_images`).
fn selection(args: &Value, shown: usize) -> Result<Selection, String> {
    let wrong = || "\"numbers\" must be an array of item numbers or \"all\"".to_string();
    let value = args.get("numbers").ok_or_else(wrong)?;
    if let Some(word) = value.as_str() {
        return if word == "all" {
            Ok(Selection::All)
        } else {
            Err(wrong())
        };
    }
    let numbers = value.as_array().ok_or_else(wrong)?;
    let mut picked: Vec<usize> = Vec::new();
    for number in numbers {
        let whole = number
            .as_u64()
            .ok_or("item numbers must be whole numbers")?;
        let n = usize::try_from(whole).map_err(|_| "item numbers must be whole numbers")?;
        if n == 0 || n > shown {
            return Err(format!(
                "item number {n} is not in the shown list; the items are numbered 1..={shown}"
            ));
        }
        if !picked.contains(&n) {
            picked.push(n);
        }
    }
    if picked.is_empty() {
        return Err("\"numbers\" must not be empty".to_string());
    }
    Ok(Selection::Numbers(picked))
}

/// Fetches the stored links of the shown knowledge items:
/// `fetch_links {"numbers": [int]}` or `fetch_links {"numbers": "all"}`. One tool
/// call whatever the number of links; the fetches draw from the answer's shared
/// budget of [`MAX_FETCHES_PER_ANSWER`], and a URL this answer already tried is
/// never fetched again.
#[derive(Debug, Default)]
pub struct FetchLinks;

#[async_trait]
impl Tool for FetchLinks {
    fn name(&self) -> &str {
        "fetch_links"
    }

    fn describe(&self) -> &str {
        "fetch_links {\"numbers\": [int] | \"all\"} — fetch the stored links of the \
         knowledge items with these numbers (or of every shown item with \"all\", which \
         skips items that already have a price — naming a number fetches it anyway); \
         reports the price found per item and stores a price the item did not have"
    }

    async fn call(&self, args: &Value, ctx: &ToolCtx) -> Result<String, String> {
        // The shown numbers and the picked items' ids, under one lock: the lock ends
        // before the await (the guard is not `Send`), and the numbers are validated
        // against the same list they index.
        let (picked, skip_priced): (Vec<(usize, ItemId)>, bool) = {
            let items = ctx
                .numbered_items
                .lock()
                .map_err(|_| "the item record is broken".to_string())?;
            let selection = selection(args, items.len())?;
            // "all" spends no fetch on an item that already has a price: naming the
            // number fetches it anyway.
            let skip_priced = matches!(selection, Selection::All);
            let picked = match selection {
                Selection::All => items
                    .iter()
                    .enumerate()
                    .map(|(position, id)| (position + 1, *id))
                    .collect(),
                Selection::Numbers(numbers) => numbers.iter().map(|n| (*n, items[n - 1])).collect(),
            };
            (picked, skip_priced)
        };
        let ids: Vec<ItemId> = picked.iter().map(|(_, id)| *id).collect();
        let found: BTreeMap<ItemId, Item> = ctx
            .deps
            .store
            .items_by_id(&ids)
            .await
            .map_err(|e| format!("could not read the items: {e}"))?
            .into_iter()
            .map(|item| (item.id, item))
            .collect();

        let mut lines: Vec<String> = Vec::new();
        let mut stored: BTreeMap<ItemId, String> = BTreeMap::new();
        // The price lines whose ending waits for the store to answer: their index in
        // `lines`, suffixed `(stored)` or `(not stored)` once `store_prices` says
        // whether it stored — the model is told the truth, not what was hoped.
        let mut pending: Vec<usize> = Vec::new();
        let mut unfetched = 0usize;
        for (number, id) in &picked {
            let Some(item) = found.get(id) else {
                lines.push(format!(
                    "- #{number} — that item is not in the store any more"
                ));
                continue;
            };
            // a `Sensitive` item's link must not leave the machine.
            if item.sensitivity == Sensitivity::Sensitive {
                lines.push(format!(
                    "- #{number} \"{}\" — skipped, the item is sensitive",
                    item.title
                ));
                continue;
            }
            let Some(url) = item.url.as_deref() else {
                lines.push(format!(
                    "- #{number} \"{}\" — skipped, no link stored",
                    item.title
                ));
                continue;
            };
            // "all" spends no fetch on an item that already has a price — naming
            // the number fetches it anyway.
            if skip_priced && item.price.is_some() {
                lines.push(format!(
                    "- #{number} \"{}\" — skipped, already has a price",
                    item.title
                ));
                continue;
            }
            // One URL is never fetched twice in one answer.
            if ctx.state.has_tried(url) {
                lines.push(format!(
                    "- #{number} \"{}\" — skipped, its link was already fetched in this answer",
                    item.title
                ));
                continue;
            }
            // The shared budget: when it runs out the rest is
            // counted, and the result says how many links were left unfetched.
            if !ctx.state.take_fetch() {
                unfetched += 1;
                continue;
            }
            ctx.state.remember_url(url);
            match ctx.deps.fetcher.fetch(url).await {
                Ok(page) => match (&page.price, item.price.is_none(), item.status.is_live()) {
                    // A price the item did not have and is live: stored as the price
                    // prefetch always stored it — logged, undoable, never overwriting.
                    // The ending is written once the store answers (below).
                    (Some(price), true, true) => {
                        let text = prices::format_price(price);
                        stored.insert(*id, text.clone());
                        pending.push(lines.len());
                        lines.push(format!("- #{number} \"{}\" — price {text}", item.title));
                    }
                    // A price for an item that is not live: reported, not stored —
                    // the line ends with its own reason, never with the store's answer.
                    (Some(price), true, false) => lines.push(format!(
                        "- #{number} \"{}\" — price {} (not stored, the item is closed)",
                        item.title,
                        prices::format_price(price)
                    )),
                    (Some(_), false, _) => lines.push(format!(
                        "- #{number} \"{}\" — already has a price, kept",
                        item.title
                    )),
                    (None, _, _) => {
                        lines.push(format!("- #{number} \"{}\" — no price", item.title))
                    }
                },
                Err(FetchError::Blocked { status }) => lines.push(format!(
                    "- #{number} \"{}\" — the site blocked the page (HTTP {status})",
                    item.title
                )),
                Err(e) => lines.push(format!(
                    "- #{number} \"{}\" — could not fetch: {e}",
                    item.title
                )),
            }
        }
        // No lines at all — nothing was picked (nothing shown): say so plainly.
        if lines.is_empty() {
            return Ok("nothing to fetch".to_string());
        }
        if !stored.is_empty() {
            let stored_now = prices::store_prices(&ctx.deps, ctx.capture, &stored)
                .await
                .map_err(|e| {
                    format!("the pages were fetched but the prices could not be stored: {e}")
                })?;
            let ending = if stored_now {
                " (stored)"
            } else {
                " (not stored)"
            };
            for index in &pending {
                lines[*index].push_str(ending);
            }
        }
        if unfetched > 0 {
            lines.push(format!(
                "{unfetched} more links not fetched (limit {MAX_FETCHES_PER_ANSWER})"
            ));
        }
        Ok(lines.join("\n"))
    }
}
