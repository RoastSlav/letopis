//! The `/page` command: the standing pages from the chat. `show` without a
//! name lists them; `show <name>` shows the named page, and `me` — or the user's
//! own name or alias — shows the user's page; `archive <name>` archives
//! one — a logged, undoable page run like any other. Discord carries both as subcommands (a plain option next to one is refused), and
//! the adapter flattens them: `/page show name:mira` arrives as `show` + `name`. No
//! model calls: the pages are read from the store, the archive written through it.

use super::{MORE_LINE_RESERVE, REPLY_LIMIT, Reply, text};
use crate::deps::Deps;
use crate::dream::pages::owner_item;
use crate::error::EngineError;
use crate::text::cap_line;
use letopis_core::aliases::fold;
use letopis_core::change::{ChangeOp, ChangeSet, RunKind};
use letopis_core::chat::Command;
use letopis_core::error::StoreError;
use letopis_core::ids::ItemId;
use letopis_core::item::Item;
use letopis_core::pages::{BuiltIn, KnowledgePage, PageScope};
use std::collections::HashMap;

/// The footer of the `/page` list: what the command takes.
const PAGE_FOOTER: &str = "/page show <name> shows one, /page archive <name> archives one.";

/// One block's text cap in a shown page: blocks are capped at 300 characters at the
/// source, and the cap plus the section headings keep the reply inside the platform
/// limit.
const BLOCK_CAP: usize = 200;

/// A question's cap on a disambiguation list line.
const QUESTION_LINE_CAP: usize = 80;

/// Runs one `/page` command. The adapter flattens the subcommands: `archive` first
/// (its `name` required), otherwise `show` — with a `name` it shows that page,
/// without one it lists them.
pub(super) async fn run(deps: &Deps, cmd: &Command) -> Result<Reply, EngineError> {
    if cmd.options.iter().any(|(name, _)| name == "archive") {
        return archive(deps, cmd).await;
    }
    let Some(query) = option(cmd, "name") else {
        return list(deps).await;
    };
    show(deps, query).await
}

/// `/page` with no argument: every page, newest update first, numbered, inside the
/// platform's message limit.
async fn list(deps: &Deps) -> Result<Reply, EngineError> {
    let pages = deps.store.list_pages(true).await?;
    if pages.is_empty() {
        return Ok(text(
            "No pages yet. I keep one for you, and for the people in your life.",
        ));
    }
    let header = "pages:".to_string();
    let mut used = header.chars().count();
    let mut lines = vec![header];
    // The footer and the "…and N more" line stay in reserve, so the reply fits one
    // message, the same rule `/tests` follows.
    let reserved = PAGE_FOOTER.chars().count() + MORE_LINE_RESERVE.chars().count() + 2;
    let mut shown = 0;
    for (i, page) in pages.iter().enumerate() {
        let line = format!(
            "{}. {} ({})",
            i + 1,
            cap_line(&page.question, 60),
            scope_label(page)
        );
        if used + line.chars().count() + 1 + reserved > REPLY_LIMIT {
            break;
        }
        used += line.chars().count() + 1;
        lines.push(line);
        shown += 1;
    }
    if shown < pages.len() {
        lines.push(format!("…and {} more", pages.len() - shown));
    }
    lines.push(PAGE_FOOTER.to_string());
    Ok(text(lines.join("\n")))
}

/// `/page <name>`: the page whose question or scope item's title holds the name.
/// `me` is the user's page, and so is the user's own name or one of its aliases
/// (folded and trimmed on both sides). Several matches are listed, not
/// guessed between.
async fn show(deps: &Deps, query: &str) -> Result<Reply, EngineError> {
    if query.eq_ignore_ascii_case("me") || is_owner_name(deps, query).await? {
        return me_page(deps).await;
    }
    let matches = matching(deps, query).await?;
    Ok(match matches.len() {
        0 => text(format!(
            "I don't have a page about \"{query}\". Try /page show to see what I keep."
        )),
        1 => page_reply(&matches[0]),
        many => disambiguate(&matches, many, query),
    })
}

/// The user's page: what `me` shows, whoever asked it by.
async fn me_page(deps: &Deps) -> Result<Reply, EngineError> {
    match deps.store.page_by_scope(&PageScope::Me).await? {
        Some(page) => Ok(page_reply(&page)),
        None => Ok(text(
            "I don't have your page yet — tell me something about yourself and it fills up.",
        )),
    }
}

/// Whether `query` is the user's name: folded and trimmed on both sides,
/// it equals the user item's title or one of its aliases. No owner known, or an
/// empty query, is no match — an empty query stays what it is today.
async fn is_owner_name(deps: &Deps, query: &str) -> Result<bool, EngineError> {
    let Some(owner) = owner_item(deps).await? else {
        return Ok(false);
    };
    let Some(owner) = deps.store.item(owner).await? else {
        return Ok(false);
    };
    let needle = fold(query.trim());
    Ok(std::iter::once(owner.title.as_str())
        .chain(owner.aliases.iter().map(String::as_str))
        .any(|name| fold(name.trim()) == needle))
}

/// `/page archive <name>`: the named page goes to the archive — kept, searchable,
/// back with `/undo`. The user's call, so any page goes, built-in or not — the
/// owner archives what the dream never would; the run is logged like any change,
/// and its user kind is kept on the page as `archived_by` — the
/// dream never un-archives what the user archived.
async fn archive(deps: &Deps, cmd: &Command) -> Result<Reply, EngineError> {
    let Some(name) = option(cmd, "name") else {
        return Ok(text(
            "Which one? Try /page archive <name> — the question or person from /page show.",
        ));
    };
    let matches = matching(deps, name).await?;
    let Some(page) = matches.first() else {
        return Ok(text(format!(
            "I don't have a page about \"{name}\". Try /page show to see what I keep."
        )));
    };
    if matches.len() > 1 {
        return Ok(disambiguate(&matches, matches.len(), name));
    }
    if page.archived {
        return Ok(text(format!("\"{}\" is already archived.", page.question)));
    }
    let set = ChangeSet {
        // A user run: the run kind records whose action it was, and the store keeps it
        // as the page's `archived_by` — the dream never
        // un-archives what the user archived.
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::UpdatePage {
            id: page.id,
            question: None,
            sections: page.sections.clone(),
            sensitivity: page.sensitivity,
            archived: true,
            refreshed_at: page.refreshed_at,
            reason: "the owner archived it from /page".to_string(),
        }],
        role: None,
        model: None,
    };
    // the store checks the version the user's page was read at, so a change
    // that landed while the command ran is refused, not overwritten.
    match deps
        .store
        .apply_if_unchanged(set, &[(page.id, page.version)], deps.clock.now())
        .await
    {
        Err(StoreError::Conflict(_)) => return Ok(text("That page changed just now. Try again.")),
        result => result?,
    };
    Ok(text(format!(
        "Archived: \"{}\". /undo brings it back.",
        page.question
    )))
}

/// The pages whose question, or whose scope item's title, holds `query`
/// (case-insensitive). One page per scope, so a person's pages all match their name.
async fn matching(deps: &Deps, query: &str) -> Result<Vec<KnowledgePage>, EngineError> {
    let needle = query.to_lowercase();
    let pages = deps.store.list_pages(true).await?;
    // The scope items of the pages whose question did not match, read in
    // one batch — the same items the loop read one `item` per page.
    let mut scope_ids: Vec<ItemId> = Vec::new();
    for page in &pages {
        if page.question.to_lowercase().contains(&needle) {
            continue;
        }
        if let PageScope::Person { item } | PageScope::Project { item } = &page.scope {
            scope_ids.push(*item);
        }
    }
    let items: HashMap<ItemId, Item> = deps
        .store
        .items_by_id(&scope_ids)
        .await?
        .into_iter()
        .map(|item| (item.id, item))
        .collect();
    let mut out = Vec::new();
    for page in pages {
        if page.question.to_lowercase().contains(&needle) {
            out.push(page);
            continue;
        }
        match &page.scope {
            PageScope::Person { item } | PageScope::Project { item }
                if items
                    .get(item)
                    .is_some_and(|item| item.title.to_lowercase().contains(&needle)) =>
            {
                out.push(page);
            }
            _ => {}
        }
    }
    Ok(out)
}

/// One page shown: the question, what kind of page it is (archived or not), then the
/// sections with their blocks, cut to fit one message.
fn page_reply(page: &KnowledgePage) -> Reply {
    let mut state = vec![match page.built_in {
        Some(BuiltIn::Me) => "me page",
        Some(BuiltIn::Person) => "person page",
        None => "page",
    }];
    if page.archived {
        state.push("archived");
    }
    let mut lines = vec![page.question.clone(), format!("({})", state.join(", "))];
    let mut used: usize = lines.iter().map(|line| line.chars().count() + 1).sum();
    for section in &page.sections {
        if section.blocks.is_empty() {
            continue;
        }
        let heading = format!("## {}", section.name);
        if used + heading.chars().count() + 1 > REPLY_LIMIT {
            lines.push("…".to_string());
            break;
        }
        used += heading.chars().count() + 1;
        lines.push(heading);
        for block in &section.blocks {
            let line = format!("- {}", cap_line(&block.text, BLOCK_CAP));
            if used + line.chars().count() + 1 > REPLY_LIMIT {
                lines.push("…".to_string());
                return text(lines.join("\n"));
            }
            used += line.chars().count() + 1;
            lines.push(line);
        }
    }
    text(lines.join("\n"))
}

/// The reply when several pages match: they are listed, and the user is told to be
/// more specific — no guessing between matches.
fn disambiguate(matches: &[KnowledgePage], count: usize, query: &str) -> Reply {
    let mut lines = vec![format!("{count} pages match \"{query}\":")];
    for page in matches {
        lines.push(format!("- {}", cap_line(&page.question, QUESTION_LINE_CAP)));
    }
    lines.push("Use the full question.".to_string());
    text(lines.join("\n"))
}

/// What a page is, for the list lines: the built-in kind, or the scope it stands on.
fn scope_label(page: &KnowledgePage) -> String {
    match &page.scope {
        PageScope::Me => "me".to_string(),
        PageScope::Person { .. } => "person".to_string(),
        PageScope::Project { .. } => "project".to_string(),
        PageScope::Topic { topic } => format!("topic: {}", topic.as_str()),
        PageScope::WaitingOn { value } => format!("waiting on {value}"),
        PageScope::Query { text } => format!("question: {}", cap_line(text, 40)),
    }
}

/// A named option's value.
fn option<'a>(cmd: &'a Command, name: &str) -> Option<&'a str> {
    cmd.options
        .iter()
        .find(|(option_name, _)| option_name == name)
        .map(|(_, value)| value.as_str())
}
