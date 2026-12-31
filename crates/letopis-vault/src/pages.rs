//! Pure rendering of the vault's page notes: one Markdown file per standing
//! page, grouped — the me page, `Pages/People/<name>`, the areas that exist in the
//! data (`Pages/<project or topic>/<page>`), `Pages/Archive/` for the archived ones —
//! plus `Pages/Index.md`, which lists them by group. No I/O here; deterministic: the
//! same pages give the same files byte for byte. The wiki-link targets for person and
//! project notes mirror [`super::render`]'s path rules, so a page links to the item
//! it stands for.

use letopis_core::ids::{ItemId, PageId};
use letopis_core::pages::{KnowledgePage, PageScope};
use std::collections::{BTreeMap, BTreeSet};

use super::render::{BANNER, safe_title, stamp, yaml_scalar};

/// The index file's own path: it owns `Pages/Index.md`, and a page whose stem would
/// land there gets a numbered name instead.
const INDEX_PATH: &str = "Pages/Index.md";

/// Renders every page into a (path, Markdown) note, plus the index, sorted by path.
/// `titles` maps the Person and Project items a scope holds to their titles — the
/// group names and the links. The caller decides which pages may reach the vault:
/// `sensitive` pages never do — the export job filters them before calling.
#[must_use]
pub fn page_notes(
    pages: &[KnowledgePage],
    titles: &BTreeMap<ItemId, String>,
) -> Vec<(String, String)> {
    let paths = assign_paths(pages, titles);
    let mut out: Vec<(String, String)> = Vec::with_capacity(pages.len() + 1);
    for page in pages {
        let Some(path) = paths.get(&page.id) else {
            continue; // assign_paths covers every page; only defensive
        };
        let related = related_pages(page, pages, &paths);
        out.push((path.clone(), render_page(page, titles, &related)));
    }
    out.push((INDEX_PATH.to_string(), render_index(pages, &paths, titles)));
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Every page's final path: pages sharing a folder and a safe title get ` (2)`, ` (3)`…
/// appended, in id order (the first id keeps the plain name), and the index file's own
/// path stays free for the index.
fn assign_paths(
    pages: &[KnowledgePage],
    titles: &BTreeMap<ItemId, String>,
) -> BTreeMap<PageId, String> {
    let mut paths: BTreeMap<PageId, String> = BTreeMap::new();
    let mut taken: BTreeSet<String> = BTreeSet::new();
    taken.insert(INDEX_PATH.to_string());
    let mut ordered: Vec<&KnowledgePage> = pages.iter().collect();
    ordered.sort_by_key(|page| page.id); // id order: UUIDv7 sorts by creation time
    for page in ordered {
        let (dir, stem) = page_path(page, titles);
        let mut path = format!("{dir}/{stem}.md");
        let mut count = 1;
        while !taken.insert(path.clone()) {
            count += 1;
            path = format!("{dir}/{stem} ({count}).md");
        }
        paths.insert(page.id, path);
    }
    paths
}

/// The folder and the file name (without `.md`) of one page's note, before
/// de-duplication: the me page to `Pages/Me`, person pages to `Pages/People/<name>`,
/// project and topic pages under their area as it exists in the data, the rest
/// directly in `Pages/`, and every archived page to `Pages/Archive/`.
fn page_path(page: &KnowledgePage, titles: &BTreeMap<ItemId, String>) -> (String, String) {
    let stem = safe_title(&page.question);
    if page.archived {
        return ("Pages/Archive".to_string(), stem);
    }
    match &page.scope {
        PageScope::Me => ("Pages".to_string(), "Me".to_string()),
        PageScope::Person { item } => ("Pages/People".to_string(), item_stem(item, titles)),
        PageScope::Project { item } => {
            let area = item_stem(item, titles);
            (format!("Pages/{area}"), stem)
        }
        PageScope::Topic { topic } => (format!("Pages/{}", topic.as_str()), stem),
        PageScope::WaitingOn { .. } | PageScope::Query { .. } => ("Pages".to_string(), stem),
    }
}

/// A scope item's title as a safe folder or name piece; `titles` never holds one (the
/// item is gone), `"untitled"` stands in, like [`safe_title`] does for an empty title.
fn item_stem(item: &ItemId, titles: &BTreeMap<ItemId, String>) -> String {
    titles
        .get(item)
        .map_or_else(|| "untitled".to_string(), |title| safe_title(title))
}

/// One page's Markdown: frontmatter (the `id:` marker the export's stale-file removal
/// reads), the banner, the question as the title, the sections with their blocks, and
/// the links — to the person or project the page stands for, and to the pages of the
/// same folder.
fn render_page(
    page: &KnowledgePage,
    titles: &BTreeMap<ItemId, String>,
    related: &[(String, String)],
) -> String {
    let mut front = String::from("---\n");
    front.push_str(&format!("id: {}\n", page.id));
    front.push_str("kind: page\n");
    front.push_str(&format!("question: {}\n", yaml_scalar(&page.question)));
    if let Some(built_in) = page.built_in {
        front.push_str(&format!("built_in: {}\n", built_in.as_str()));
    }
    front.push_str(&format!("archived: {}\n", page.archived));
    front.push_str(&format!("updated: {}\n", stamp(page.updated_at)));
    front.push_str("---");

    let mut sections: Vec<String> = vec![BANNER.to_string(), format!("# {}", page.question)];
    for section in &page.sections {
        if section.blocks.is_empty() {
            continue;
        }
        let lines: Vec<String> = section
            .blocks
            .iter()
            .map(|block| format!("- {}", block.text))
            .collect();
        sections.push(format!("## {}\n{}", section.name, lines.join("\n")));
    }
    if let Some(link) = stands_for(page, titles) {
        sections.push(link);
    }
    if !related.is_empty() {
        let lines: Vec<String> = related
            .iter()
            .map(|(title, target)| format!("- [[{target}|{title}]]"))
            .collect();
        sections.push(format!("Related pages:\n{}", lines.join("\n")));
    }
    format!("{front}\n\n{}\n", sections.join("\n\n"))
}

/// The line linking a page to the person or project it stands for: the wiki link to
/// that item's note, whose path rule mirrors `render::note_path` (the same crate).
fn stands_for(page: &KnowledgePage, titles: &BTreeMap<ItemId, String>) -> Option<String> {
    match &page.scope {
        PageScope::Person { item } => titles.get(item).map(|title| {
            let target = format!("People/{}", safe_title(title));
            format!("About: [[{target}|{title}]]")
        }),
        PageScope::Project { item } => titles.get(item).map(|title| {
            let stem = safe_title(title);
            let target = format!("Projects/{stem}/{stem}");
            format!("Part of: [[{target}|{title}]]")
        }),
        _ => None,
    }
}

/// The pages of the same folder, as (name, path-without-`.md`) pairs, sorted: the
/// "related pages" — the pages grouped with this one.
fn related_pages(
    page: &KnowledgePage,
    pages: &[KnowledgePage],
    paths: &BTreeMap<PageId, String>,
) -> Vec<(String, String)> {
    let Some(mine) = paths.get(&page.id) else {
        return Vec::new();
    };
    let Some((dir, _)) = mine.rsplit_once('/') else {
        return Vec::new();
    };
    let mut entries: Vec<(String, String)> = Vec::new();
    for other in pages {
        if other.id == page.id {
            continue;
        }
        let Some(path) = paths.get(&other.id) else {
            continue;
        };
        let Some((other_dir, stem)) = path.rsplit_once('/') else {
            continue;
        };
        if other_dir == dir {
            let target = path.trim_end_matches(".md").to_string();
            let name = stem.trim_end_matches(".md").to_string();
            entries.push((name, target));
        }
    }
    entries.sort();
    entries.dedup();
    entries
}

/// The index note: every exported page, one line each, by group — the me page first,
/// then People, then the areas that exist in the data (sorted), then the pages
/// without an area, then the archive last. The `id:` frontmatter (a fixed marker, not
/// an item id) and the banner make the index a Letopis file like any other, so a stale
/// index is removed like a stale note.
fn render_index(
    pages: &[KnowledgePage],
    paths: &BTreeMap<PageId, String>,
    titles: &BTreeMap<ItemId, String>,
) -> String {
    let mut me: Option<String> = None;
    let mut people: Vec<String> = Vec::new();
    let mut areas: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut archive: Vec<String> = Vec::new();
    for page in pages {
        let Some(path) = paths.get(&page.id) else {
            continue;
        };
        let line = index_line(page, path, titles);
        if path == "Pages/Me.md" {
            me = Some(line);
            continue;
        }
        let rest = path.strip_prefix("Pages/").unwrap_or(path);
        match rest.rsplit_once('/') {
            Some(("People", _)) => people.push(line),
            Some(("Archive", _)) => archive.push(line),
            Some((area, _)) => areas.entry(area.to_string()).or_default().push(line),
            None => areas
                .entry("Other pages".to_string())
                .or_default()
                .push(line),
        }
    }
    let mut sections: Vec<String> = vec![BANNER.to_string(), "# Pages".to_string()];
    if let Some(line) = me {
        sections.push(line);
    }
    if !people.is_empty() {
        sections.push(format!("## People\n{}", people.join("\n")));
    }
    for (area, lines) in &areas {
        sections.push(format!("## {area}\n{}", lines.join("\n")));
    }
    if !archive.is_empty() {
        sections.push(format!("## Archive\n{}", archive.join("\n")));
    }
    let front = "---\nid: pages-index\nkind: page-index\n---";
    format!("{front}\n\n{}\n", sections.join("\n\n"))
}

/// One index line: `- [[target|name]] — the standing question`.
fn index_line(page: &KnowledgePage, path: &str, titles: &BTreeMap<ItemId, String>) -> String {
    let target = path.trim_end_matches(".md").to_string();
    let name = match &page.scope {
        PageScope::Me => "Me".to_string(),
        PageScope::Person { item } => titles.get(item).cloned().unwrap_or_else(|| stem_of(path)),
        _ => stem_of(path),
    };
    format!("- [[{target}|{name}]] — {}", page.question)
}

/// The file-name piece of a path: what is left after the last `/`, without `.md`.
fn stem_of(path: &str) -> String {
    path.rsplit_once('/')
        .map(|(_, stem)| stem.trim_end_matches(".md").to_string())
        .unwrap_or_else(|| path.to_string())
}
